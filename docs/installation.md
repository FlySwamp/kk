# Installer le backend

Un seul fichier, `film-server`. Rien d'autre à installer.

## Construire le fichier

Il faut [Rust](https://rustup.rs) 1.101 ou plus.

```bash
cargo build --release -p film-server
```

Le fichier est dans `target/release/` : `film-server.exe` sur Windows, `film-server` sur Linux.

## Windows

1. Mettez `film-server.exe` dans un dossier à lui, par exemple `%LOCALAPPDATA%\Programs\film`.
2. Lancez-le : `film-server.exe`. Il écrit `listening on http://127.0.0.1:3456`.
3. Dans une autre fenêtre, `film-server.exe token` affiche le jeton à donner à l'interface.

Pour qu'il démarre avec la session, une seule fois dans PowerShell :

```powershell
$program = "$env:LOCALAPPDATA\Programs\film\film-server.exe"
$settings = New-ScheduledTaskSettingsSet -ExecutionTimeLimit 0 -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
Register-ScheduledTask -TaskName "film" -Action (New-ScheduledTaskAction -Execute $program) `
  -Trigger (New-ScheduledTaskTrigger -AtLogOn -User $env:USERNAME) -Settings $settings
```

## Linux

```bash
mkdir -p ~/.local/bin ~/.config/systemd/user
cp film-server ~/.local/bin/
cat > ~/.config/systemd/user/film.service <<'EOF'
[Unit]
Description=Backend film

[Service]
ExecStart=%h/.local/bin/film-server
Restart=on-failure

[Install]
WantedBy=default.target
EOF
systemctl --user enable --now film
loginctl enable-linger          # continue quand la session est fermée
~/.local/bin/film-server token
```

Journal : `journalctl --user -u film`.

## Mettre à jour

1. Arrêtez le backend : `Ctrl+C`, `Stop-ScheduledTask film` sur Windows, `systemctl --user stop film` sur Linux.
2. Remplacez le fichier par le nouveau.
3. Relancez-le.

Les données ne sont pas dans ce dossier : elles restent. Une copie de la base est faite avant tout changement de format.
Le jeton ne change pas.

## Où sont les données

| | Dossier |
|---|---|
| Windows | `%LOCALAPPDATA%\film` |
| Linux | `~/.local/share/film` |
| Ailleurs | `--data-dir <dossier>` ou la variable `FILM_DATA_DIR`, à donner aussi à chaque commande |

- `film.db` : tout ce que vous avez fait. `cache.db` : peut être effacé, il se refait.
- `backups/` : une copie par jour, sept gardées.
- La clé des secrets est dans le coffre du système, ou dans `master.key` s'il n'y en a pas. **Sans elle, les liens des addons sont illisibles.**

Pour changer d'ordinateur : `film-server export sauvegarde.json`, puis sur le nouveau `film-server import sauvegarde.json`.
Les liens des addons n'y sont pas, ils contiennent des clés : il faut les recoller.

## Si ça ne démarre pas

| Message | Quoi faire |
|---|---|
| `the backend is already running on this data` | Il tourne déjà. Arrêtez-le avant de lancer une commande qui change les données. |
| Port déjà pris | `film-server --listen 127.0.0.1:3457` |
| `the database … is damaged` | `film-server recover` remet la dernière bonne copie et garde l'abîmée. |

## Depuis un autre appareil

`film-server --listen 0.0.0.0:3456 --allow-network` : tout le réseau peut alors essayer d'entrer, seul le jeton protège, et rien n'est chiffré.
Passez plutôt par un réseau privé comme Tailscale, en écoutant son adresse : `--listen 100.x.y.z:3456 --allow-network`.
