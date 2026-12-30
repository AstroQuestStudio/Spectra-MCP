# Spectra en conteneur

Un vrai Chromium, non root, **bac à sable actif**, sans aucun port ouvert : le client MCP parle au conteneur par
stdin/stdout, comme au binaire.

```bash
docker build -t spectra .
```

```bash
docker run --rm --security-opt seccomp=docker/seccomp-chrome.json spectra doctor
```

`doctor` lance un Chrome jetable et dit ce qui manque (format `spectra.doctor/1`, code de sortie 0 si tout va bien).

## Configuration MCP (durcie)

```json
{
  "mcpServers": {
    "spectra": {
      "command": "docker",
      "args": ["run", "-i", "--rm", "--read-only", "--tmpfs", "/tmp", "--cap-drop", "ALL",
               "--security-opt", "no-new-privileges",
               "--security-opt", "seccomp=/chemin/vers/Spectra-MCP/docker/seccomp-chrome.json",
               "-v", "spectra-data:/data", "-v", "/chemin/du/projet:/work", "spectra"]
    }
  }
}
```

- `/data` (volume) : profils, donc connexions et cookies. Sans volume nommé, tout disparaît avec le conteneur.
  **Un volume = un conteneur à la fois** : deux conteneurs ne voient pas leurs processus respectifs.
- `/work` : le projet (recettes, preuves, références visuelles). L'utilisateur du conteneur a l'uid 10001 : pour qu'il
  puisse y écrire, ajouter `--user "$(id -u):$(id -g)" --tmpfs /data:mode=1777`, ou ouvrir les droits de `.spectra/`.
- Joindre un serveur de développement de la machine : `--add-host host.docker.internal:host-gateway`
  et `-e SPECTRA_ALLOW_HOSTS=host.docker.internal:5173`.

## Avec ou sans fenêtre

| Mode | Réglage | Usage |
|---|---|---|
| sans fenêtre (défaut) | — | le plus léger ; le user-agent contient `HeadlessChrome` |
| avec fenêtre, écran virtuel | `-e SPECTRA_HEADED=1` | même Chrome qu'un poste de travail, pour les sites qui se comportent autrement sans fenêtre |

Le second mode ne truque rien : c'est réellement un Chrome avec fenêtre. Un user-agent modifié à la main, lui,
contredit les autres signaux du navigateur et fait refuser des pages légitimes.

## Pourquoi un profil seccomp plutôt que `--no-sandbox`

Le bac à sable sépare une page piégée du reste. Chrome le construit avec des espaces de noms, que le profil par défaut de
Docker interdit ; la recette habituelle, `--no-sandbox`, le supprime. `docker/seccomp-chrome.json` est le profil
par défaut de Docker (projet moby/profiles, Apache-2.0) plus **une** règle : `clone`, `unshare` et `chroot`.

`SPECTRA_NO_SANDBOX=1` existe pour les hôtes qui interdisent les espaces de noms utilisateur. À réserver à des
pages de confiance.

## Arrêt

`docker stop`, la fin du client (stdin fermé) ou SIGTERM ferment Chrome proprement, cookies écrits. Après un
arrêt brutal (`docker kill`, panne), le conteneur suivant repart sur le même volume sans intervention : verrous
et PID périmés sont reconnus, et un PID réattribué à un autre programme n'est jamais tué.

## Vérifier

```bash
node tests/container.mjs
```
