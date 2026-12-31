# Sécurité de Spectra

Spectra pilote un vrai Chrome pour un agent. Les pages visitées sont des données non fiables : elles peuvent
tenter de manipuler l'agent. Garde-fous, par défaut :

## Dialogues JavaScript
`alert` : fermé aussitôt (un seul bouton, sans effet), journalisé. `confirm`, `prompt`, `beforeunload` :
**jamais acceptés d'office** ; ils restent en attente, tout outil qui agit sur la page s'arrête avec une erreur
qui décrit la question, et l'agent décide avec `browser_dialog` (`accept` | `dismiss`, `text` pour un prompt).
Sans réponse sous `SPECTRA_DIALOG_TIMEOUT_S` secondes (défaut 120), la question est refusée (`dismiss`).

## Réseau (anti-SSRF)
Refusés pour `browser_navigate`, `browser_tabs action=new`, les recettes, `browser_render` et — côté Chrome,
pour chaque saut de redirection et chaque iframe — toute navigation :
schémas autres que `http`/`https` (`file:`, `data:`, `javascript:`, `chrome:`, `ftp:`, `blob:`…), boucle locale
(127/8, `::1`, `localhost`, `*.localhost`), réseaux privés (10/8, 172.16/12, 192.168/16, 100.64/10, fc00::/7,
fe80::/10), lien local et métadonnées (169.254/16, `metadata.google.internal`), noms sans point, `*.local` /
`*.internal`, formes déguisées (décimal, hexadécimal, octal, `::ffff:127.0.0.1`, NAT64, 6to4), et tout nom
dont la résolution DNS donne une adresse interne.

Dérogation, **uniquement par configuration du propriétaire** (jamais par un paramètre d'outil) :

| Source | Exemple |
|---|---|
| variable `SPECTRA_ALLOW_HOSTS` | `localhost:8080,192.168.1.20:*,*.dev.test` |
| variable `SPECTRA_BASE_URL` (autorisée d'office) | `http://localhost:8080` |
| fichier `%LOCALAPPDATA%/Spectra/net-policy.json` | `{"allow":["localhost:8080"]}` |

`hôte` seul = ports 80 et 443 ; `hôte:port` ; `hôte:*` ; `*.domaine`. `localhost:P` couvre aussi `127.0.0.1:P` et
`[::1]:P`. `SPECTRA_NET_POLICY=off` coupe tout contrôle (déconseillé). `SPECTRA_NET_GUARD=documents` (défaut) |
`all` (aussi les sous-ressources, utilisé par `browser_render`) | `off`.

Limite connue : le DNS de Chrome est indépendant du nôtre (réattribution DNS entre deux résolutions) ; le garde
revérifie chaque saut de redirection, pas chaque connexion TCP.

Le garde est posé deux fois : sur chaque onglet, et sur le navigateur entier (`frame_guard.rs`), parce que Chrome
fait tourner l'iframe d'un autre site hors de l'onglet. Conséquence : quand deux processus Spectra partagent le même
Chrome avec des listes `SPECTRA_ALLOW_HOSTS` différentes, une navigation doit être permise par les deux.

## Iframes d'un autre site
Chrome isole l'iframe d'un autre site dans son propre processus. Par défaut Spectra garde cette isolation : le
contenu du cadre n'est pas lu, et la page l'indique (`<iframe paiement (js.exemple.com) : autre site, contenu non lu>`).

`SPECTRA_FRAMES=all` lance Chrome sans isolation des sites : l'agent lit et remplit alors ces cadres. Ce que cela
coûte : une page hostile qui exploiterait une faille du moteur de rendu pourrait atteindre les données des autres
sites ouverts dans le même onglet. À réserver à des sites de confiance, avec un profil sans autres connexions. Sans
effet sur un Chrome déjà lancé.

## Port de pilotage et rattachement
Chrome est lancé avec `--remote-debugging-address=127.0.0.1` (jamais sur le réseau). Si le port du projet est déjà pris, Chrome
en choisit un autre ; Spectra lit l'adresse annoncée par CE Chrome et ne peut donc pas se brancher sur un autre par erreur. En mode `auto`, Spectra ne
s'attache qu'à un Chrome qu'**il** a lancé pour ce projet ; un autre Chrome qui répond sur le même port n'est
piloté que sur ordre explicite `mode=attach` (ou `SPECTRA_ATTACH_ANY=1`). Chrome ne permet pas de jeton sur ce port.

## Noms de recettes et de fichiers
Les noms de recettes (`.mjs`, `.json`), de références visuelles et d'étiquettes de preuves sont validés : pas de
`..`, de séparateur, de caractère de contrôle ni de nom réservé Windows ; le fichier résolu doit rester sous
`.spectra/recipes`. Une recette `.mjs` reste du code exécuté par Node avec les droits de l'utilisateur : ne
jamais en écrire à partir de contenu de page.

## Sessions concurrentes
Avec `session=<id>`, un agent n'atteint que SES onglets ; la session principale n'atteint jamais ceux d'un agent ;
`clean` et le plafond d'onglets ne ferment jamais un onglet ouvert par l'utilisateur.
