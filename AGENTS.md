# KK : guide pour les IA et les développeurs

Application Windows de films, séries et sport. Tout en Rust : GPUI dessine, mpv lit la vidéo, `film-core` fait le reste dans le même programme.

## Deux espaces Cargo

| Dossier | Contenu | Où lancer cargo |
|---|---|---|
| `crates/film-core` | Toute la logique : addons, choix de la source, debrid, reprise, base de données | racine |
| `crates/film-server` | La même logique par HTTP, et le programme `film-server` | racine |
| `clients/kk` | L'application de bureau. **Son propre espace Cargo** | `clients/kk` |

`cargo test` à la racine ne teste pas l'application, et l'inverse non plus.

## Où chercher

La carte des fichiers de l'application est dans [`clients/kk/README.md`](clients/kk/README.md), celle de l'API dans [`docs/interface.md`](docs/interface.md).

- De l'écran au moteur : une page de `src/pages` appelle `engine::ask` (lire) ou `engine::tell` (changer), qui appelle une fonction de `film_core::Core`. Le moteur envoie un `Event`, et la page se recharge avec `engine::on_change`.
- Un réglage de l'interface : l'ajouter dans `prefs.rs` (`schema`), son nom dans `pages/settings/mod.rs`.
- Une route HTTP : `crates/film-server/src/routes`, puis refaire `openapi.json`.
- La base : une nouvelle migration dans `crates/film-core/migrations`. Ne jamais changer une ancienne : elle a déjà servi chez des gens.

## Règles du code

- Pas de `unwrap`, `expect` ni `panic!` hors des tests : clippy refuse. `unsafe` est interdit dans `crates/`, et expliqué par `// SAFETY:` dans `clients/kk`.
- Jamais d'attente sur le fil de l'interface : le réseau et le disque passent par `engine::ask`.
- Les liens des addons et les clés sont des secrets : jamais dans un journal, une erreur, une sauvegarde ou un test. `crates/film-server/tests/secrets.rs` le vérifie.
- Une adresse donnée par un addon n'est pas sûre : elle passe par `film-core/src/network`.
- Textes à l'écran : en anglais, très courts. Un titre, quatre mots au plus dessous.
- Tout bouton a un `aria_label` et marche au clavier.
- Les commentaires disent pourquoi, pas quoi. Une nouvelle logique vient avec un test.
- `clients/kk/vendor` : copies modifiées de deux bibliothèques. Tout changement se note dans leur README.

## Vérifier

À la racine, si `crates/` a changé :

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run -p film-server -- openapi > openapi.json   # si une route a changé
```

Dans `clients/kk`, si l'application a changé :

```bash
cargo fmt --check
cargo clippy --all-targets --features driver -- -D warnings
cargo test
```

Puis la voir marcher. La version `driver` obéit à un script, sans fenêtre visible et sans son :

```bash
cargo build --features driver
cp lib/libmpv-2.dll target/debug/
printf 'resize 1440 900\nwait 3000\nclick id:nav-search\nwait 1500\nscreenshot search.png\nquit\n' \
  | GPUI_KIT_DRIVER=stdin FILM_DATA_DIR=./data-test target/debug/kk.exe
```

- `FILM_DATA_DIR` : toujours un dossier d'essai, jamais les vraies données.
- `KK_OPEN=series/tt1748166` ouvre une fiche, `KK_VIDEO=<fichier>` lit une vidéo à soi, `KK_NAMES=<fichier>` écrit le nom et la place de chaque bouton.
- Commandes : `move`, `click`, `drag`, `scroll`, `key`, `wait`, `screenshot`, `resize`, `quit`.

## Faire une version

`clients/kk/release.ps1` construit et range tout dans `KK.zip`.
