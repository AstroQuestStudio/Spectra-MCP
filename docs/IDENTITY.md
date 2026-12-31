# Sites protégés : s'identifier plutôt que se déguiser

Se déguiser en humain est une course perdue : chaque mensonge (user-agent, empreinte WebGL, faux plugins) contredit un
autre signal et devient lui-même la signature d'un robot. Spectra l'a vécu : un user-agent réécrit vidait
`navigator.userAgentData.brands` et faisait refuser des connexions.

Spectra fait trois choses à la place :

1. **Un vrai navigateur, cohérent** : Chrome non modifié ; `SPECTRA_HEADED=1` en conteneur pour une vraie fenêtre.
2. **Une identité vérifiable** (Web Bot Auth) : les navigations sont signées, le site sait qui vient et décide.
3. **Les murs nommés** : l'agent sait qu'il n'a PAS reçu la page, et quoi faire.

Spectra ne résout pas les CAPTCHA et ne contourne pas un refus.

## Activer l'identité

Désactivée par défaut. Réglable uniquement par le propriétaire : aucun outil MCP ne l'active ni ne la lit.

```bash
spectra-server identity init
```

Crée la clé privée Ed25519 dans `<données>/Spectra/identity/ed25519.pem` (lisible par vous seul, jamais écrasée).
La sauvegarder : la perdre oblige à se réenregistrer.

```bash
SPECTRA_BOT_AUTH_AGENT=https://bot.exemple.fr spectra-server identity directory --ttl 86400
```

Donne l'URL, les en-têtes signés et le corps à publier sur **votre** domaine. La signature de l'annuaire expire : relancer
la commande (tâche planifiée) avant la fin de `--ttl`. Seule la clé publique est publiée.

| Variable | Rôle |
|---|---|
| `SPECTRA_BOT_AUTH_AGENT` | origine https qui publie la clé ; **active** la signature |
| `SPECTRA_BOT_AUTH_KEY` | autre emplacement de la clé privée |
| `SPECTRA_BOT_AUTH_HOSTS` | ne signer que pour ces hôtes : `exemple.fr,*.exemple.fr` (vide : tous) |
| `SPECTRA_BOT_AUTH_FORMAT` | `cloudflare` (défaut) ou `ietf` |

Vérifier une signature : `spectra-server identity sign <url>` donne les en-têtes à passer à `curl`. Cloudflare publie un
point de contrôle, `https://crawltest.com/cdn-cgi/web-bot-auth` (200 : vérifié, 401 : format correct mais clé inconnue).
Pour être reconnu, enregistrer l'annuaire dans le tableau de bord Cloudflare (BotBase, méthode Web Bot Auth).

## Ce qui est signé

- Le **document principal** seulement, à chaque saut de redirection, avec une signature liée à l'hôte, un nonce et 60 s de
  validité. Ni les iframes, ni les images, ni les appels `fetch` : un tiers n'apprend pas qui visite la page.
- En https seulement (boucle locale exceptée).
- **Signer, c'est être reconnaissable** d'un site à l'autre. `SPECTRA_BOT_AUTH_HOSTS` limite cela.

Être identifié ne donne aucun droit : le site peut toujours refuser.

## Deux formats

Les sources se contredisent (constaté le 2026-12-30). La documentation de Cloudflare exige `Signature-Agent` en simple
chaîne et dit rejeter le dictionnaire ; `draft-ietf-webbotauth-httpsig-protocol-01` impose le dictionnaire. Le défaut suit
la documentation du vérificateur déployé. Ce jour-là, son point de contrôle a pourtant reconnu les deux formats (401 « clé
inconnue » avec une clé jetable, donc signature bien formée) ; aucune clé enregistrée n'a encore été essayée. Les deux sont testés sur les vecteurs officiels du brouillon (E.2.1, E.2.2, E.2.3).

## Les murs

`browser_navigate` commence sa réponse par une ligne `🧱`, et `spectra.render/1` porte un champ `wall`, quand la page
reçue est un contrôle : Cloudflare, AWS WAF, DataDome, HUMAN, Akamai, Imperva, CAPTCHA générique, HTTP 429.

| `kind` | Sens | Conduite |
|---|---|---|
| `challenge` | contrôle automatique | attendre sans recharger, sinon passer la main |
| `captcha` | épreuve pour humain | l'utilisateur la passe dans la fenêtre Chrome |
| `block` | refus | chercher une API ou demander l'accès |
| `rate_limit` | trop de requêtes | réessayer après `retry_after_s` |

La détection préfère manquer un mur que d'en inventer un : une page normale qui contient un CAPTCHA (formulaire de
connexion) ou les en-têtes d'un de ces éditeurs n'est pas signalée. Seuls les en-têtes de Cloudflare
(`cf-mitigated`) et d'AWS (`x-amzn-waf-action`) sont explicites ; les autres règles sont des indices, testés sur des
pages reconstituées et non sur les sites réels.
