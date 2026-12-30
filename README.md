<img src="assets/icon.svg" width="72" height="72" alt="">

# KK

Films, séries, anime et sport en direct sur Windows, avec tes propres addons Stremio.
Tout est en Rust : l'interface, le moteur et le lecteur dans un seul programme.

![Un film dans le lecteur](docs/lecteur.jpg)

**KK ne contient aucun film.** Il lit seulement ce que tes addons lui donnent. À toi de respecter la loi de ton pays.

## Installer

1. Télécharge `KK.zip` dans la [dernière version](https://github.com/FlySwamp/kk/releases/latest).
2. Décompresse-le sur le disque principal du PC. Depuis un disque USB, la première ouverture est plus lente.
3. Ouvre `kk.exe`. Le fichier `libmpv-2.dll` doit rester à côté.

Windows peut afficher « Windows a protégé votre ordinateur », car le programme n'est pas signé : *Informations complémentaires*, puis *Exécuter quand même*.

**Les mises à jour se font dans KK** (depuis la 0.1.2) : quand une nouvelle version sort, un bouton *Update* apparaît en haut. Un clic, et KK se rouvre à jour, avec tes addons et tes réglages. Pour vérifier à la main : *Settings → About*.

Il faut Windows 10 ou 11, 64 bits. Essayé sur Windows 11 seulement. Le bouton HDR demande Windows 11 24H2.

## Ajouter un addon

À la première ouverture, KK ajoute seul de quoi remplir l'accueil : les affiches, les anime et les sous-titres. Pour lire des vidéos, il lui faut d'autres addons.

*Settings → Addons*, colle le lien de l'addon, valide. Tu peux aussi tout reprendre d'un compte Stremio : *Settings → App → Import from Stremio*.

### Une bonne base

Ceux avec lesquels KK est utilisé et essayé. Ce sont des services publics, faits par d'autres.

**À coller tel quel :**

| Addon | Sert à | Lien |
|---|---|---|
| Torrentio | Vidéos | `https://torrentio.strem.fun/manifest.json` |
| Comet | Vidéos | `https://comet.feels.legal/manifest.json` |
| Meteor | Vidéos | `https://meteorfortheweebs.midnightignite.me/manifest.json` |
| WebStreamrMBG | Vidéos | `https://87d6a6ef6b58-webstreamrmbg.baby-beamup.club/manifest.json` |
| Streailer | Bandes-annonces | `https://streailer.elfhosted.com/manifest.json` |

**À régler d'abord :** ouvre la page, choisis tes options, puis copie le lien qu'elle te donne.

| Addon | Sert à | Page |
|---|---|---|
| OpenSubtitles PRO | Sous-titres | https://opensubtitlesv3-pro.dexter21767.com/configure |
| SubSense | Sous-titres | https://subsense.nepiraw.com/configure |
| AIO Metadata | Plus de rangées sur l'accueil | https://aiometadata.elfhosted.com/configure |

**Les matchs en direct :** ouvre la page *Sport*. Elle montre les trois étapes, et KK ajoute l'addon seul quand tu reviens avec ton lien.

### Tout préparer pour quelqu'un

Mets un fichier `addons.txt` à côté de `kk.exe`, avec un lien par ligne. KK les ajoute à sa première ouverture : la personne n'a rien à faire. N'y mets jamais un lien qui contient ta clé.

> Le lien d'un addon contient souvent une clé personnelle. Ne le partage pas, même dans une capture d'écran.

## Ce qu'il fait

- La meilleure version est choisie seule, 4K HDR d'abord, et une version cassée est remplacée par la suivante.
- Un anime est une seule fiche, avec toutes ses saisons et ses films. Les films d'une saga sont ensemble, dans l'ordre.
- Reprise où tu en étais, épisode suivant, passage de l'intro et du générique.
- Sous-titres et voix dans ta langue, gardés pour toute la série.
- Sport : les matchs du jour, le direct, tes équipes.
- Debrid, facultatif : TorBox, Real-Debrid, AllDebrid, Premiumize.
- Ce que tu regardes et tes réglages restent sur ton PC, dans `%LOCALAPPDATA%\film`.

## Modifier KK

Tout est là et tout se change. Il faut [Rust](https://rustup.rs) 1.101 ou plus, et les *Build Tools* C++ de Visual Studio.

```bash
git clone https://github.com/FlySwamp/kk
cd kk/clients/kk
# copie libmpv-2.dll, pris dans KK.zip, dans le dossier lib/
cargo build --release
```

Copie ensuite `lib/libmpv-2.dll` à côté de `target/release/kk.exe`.

| Je veux changer | C'est ici |
|---|---|
| Une page | `clients/kk/src/pages/` |
| Le lecteur | `clients/kk/src/player/` |
| Les couleurs, le verre, les icônes | `clients/kk/src/look.rs`, `glass.rs`, `icons.rs` |
| Une erreur affichée, le nom d'une langue | `clients/kk/src/words.rs` |
| Le choix de la meilleure version | `crates/film-core/src/playback/rank.rs` |
| Un service debrid | `crates/film-core/src/services/debrid/` |

- Avec une IA (Claude Code, Codex, Cursor...) : le guide pour elle est [`AGENTS.md`](AGENTS.md). Ouvre le dossier et demande.
- L'application en détail, avec ses mesures : [`clients/kk`](clients/kk/README.md)
- Le moteur seul, sur un serveur : [installation](docs/installation.md)
- Faire une autre interface : [guide](docs/interface.md), [`openapi.json`](openapi.json), [client d'exemple](clients/typescript)

## Licence

[GPL-3.0](LICENSE) : tu peux utiliser, modifier et partager KK. Si tu partages ta version, partage aussi son code, sous la même licence.

Merci à [mpv](https://mpv.io), [anime-lists](https://github.com/Fribb/anime-lists), [Wikidata](https://www.wikidata.org), [GPUI](https://gpui.rs), [Nuvio](https://github.com/NuvioMedia), [stremio-core](https://github.com/Stremio/stremio-core) et [librqbit](https://github.com/ikatson/rqbit). Le `libmpv-2.dll` de `KK.zip` vient de Nuvio Desktop : c'est mpv, au commit [`f6c116491`](https://github.com/mpv-player/mpv/commit/f6c116491). KK n'est lié ni à Stremio, ni aux services dont il montre le logo.
