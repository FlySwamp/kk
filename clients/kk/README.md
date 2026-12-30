# KK

L'application, tout en Rust. Une seule fenêtre et un seul programme : le moteur (`film-core`) tourne dedans, l'interface est dessinée par la carte graphique ([GPUI](https://gpui.rs)), et la vidéo est lue par [mpv](https://mpv.io).

## Construire

1. Copier `libmpv-2.dll` dans `lib/` : celle de `KK.zip`, ou une version 0.41 ou plus (la 0.40 toute simple montre mal le HDR sur un écran normal).
2. `cargo build --release`
3. Copier `lib/libmpv-2.dll` à côté de `kk.exe`.

Pour donner KK à d'autres : `release.ps1` fait un `KK.zip` qui marche sur un PC sans rien d'installé.

Les données sont dans `%LOCALAPPDATA%\film`, ou dans le dossier donné par `FILM_DATA_DIR`. Un seul KK (ou `film-server`) à la fois sur un même dossier.

## Dans le code

| Fichier | Rôle |
|---|---|
| `src/engine.rs` | Démarre le moteur, lui pose les questions, écoute ses changements |
| `src/first.rs` | Première ouverture : ajoute les addons de base, puis ceux de `addons.txt` |
| `src/update.rs` | Nouvelle version : trouvée sur GitHub, vérifiée, mise à la place de celle-ci |
| `src/shell.rs` | La fenêtre : barre du haut, pages, retour, petits messages |
| `src/ui.rs`, `src/cards.rs` | Boutons, listes, défilement ; cartes et rangées |
| `src/glass.rs` | Le verre : barre, bouton, groupe de choix avec sa goutte, interrupteur, curseur |
| `src/words.rs` | Tous les mots : erreurs, noms des langues (donnés par Windows), noms des rangées sans le nom de l'addon |
| `src/pictures.rs` | Affiches : gardées sur le disque (200 Mo au plus), en mémoire à la taille dessinée |
| `src/prefs.rs` | Réglages propres à l'interface (lecteur, sous-titres, taille des affiches) |
| `src/versions.rs` | Choix de la version, sur la fiche et dans le lecteur |
| `src/pages/` | Une page par fichier. `sport/guide.rs` explique comment avoir le direct |
| `src/player/` | `mod` : ce que fait le lecteur · `view` : ce qu'il dessine · `video`, `mpv` : l'image · `scout` : petite image de la barre de temps · `hdr` : HDR de l'écran · `mini` : petite fenêtre · `live` : match en direct · `bar` : barre du temps · `panels` : fenêtres des boutons · `press` : gestes · `tracks` : voix et sous-titres |
| `vendor/gpui`, `vendor/gpui_renderer_d3d11` | Copies des bibliothèques, avec le verre et l'interface au-dessus de la vidéo : voir leurs README |
| `src/icons.rs`, `assets/icons/` | Les petites icônes de la maquette, une seule famille |
| `src/disks.rs` | Sur quel disque les vidéos reçues sont gardées |
| `build.rs`, `assets/kk.ico` | L'icône du programme |

## Tester sans rien voir à l'écran

```bash
cargo test
cargo build --features driver
printf 'resize 1440 900\nclick id:nav-movies\nscreenshot movies.png\n' | GPUI_KIT_DRIVER=stdin FILM_DATA_DIR=copie-des-donnees kk.exe
```

Avec `driver`, un script clique dans la vraie fenêtre, qui reste cachée et sans son. Le plein écran, lui, se verrait : lancer ces tests sur un bureau Windows à part (`CreateDesktopW`). `KK_OPEN=series/tt1748166` ouvre une fiche directement. Le programme écrit le temps de chaque étape (`@245 picture`).

## Mesures

Le 2026-12-28, version finale, PC avec une RTX 4060, 10 addons.

| Mesure | Résultat |
|---|---|
| Démarrage jusqu'à l'accueil affiché | 0,2 à 0,4 s, dont 0,15 s pour la carte graphique |
| Ouvrir une page | moins de 2 ms |
| Clic sur Play jusqu'à l'image | 0,24 à 0,32 s |
| Le même, version jamais préparée | 1 à 5 s. Une version qui ne montre rien en 25 s est remplacée (40 s si elle a été choisie), par une autre aussi belle |
| Réseau pendant un film partagé | 3,4 Mo/s reçus, comme Stremio (le double de ce que la vidéo demande si elle est plus lourde), 0,2 Mo/s envoyés au plus. Plus rien quelques secondes après avoir quitté le lecteur |
| Disque | la vidéo en cours, puis 2 Go gardés au plus, comme Stremio |
| Épisode suivant, tout seul | 0,03 à 0,15 s |
| Reculer, avancer de 10 s, passer l'intro | 0,02 à 0,3 s |
| Sauter loin, partie pas encore reçue | 0,05 à 0,6 s le plus souvent, 3 s au pire : KK lit l'endroit dès que la souris se pose sur la barre |
| Sport en direct | 0,3 à 0,6 s, coupure réparée seule |
| Version cassée, passage à la suivante | 0,06 s |
| Processeur au repos · pendant un film | 0,1 % · 0,6 à 3 % |
| Mémoire au repos · 52 rangées déroulées · pendant un film | 130 Mo · 150 Mo · 450 à 690 Mo, rendus en quittant le lecteur |
| Image au survol de la barre de temps | 0,08 à 0,25 s, puis 0,1 à 1,2 s si la partie n'est pas encore reçue |
| Page Sport | moins de 0,5 s |
| Fiche ouverte, film pas lancé | le début du film, puis 0,5 Mo/s, puis plus rien au bout de 40 s |
| 40 cycles rapides (ouvrir, sauter, fermer, changer de page) | aucun plantage, 148 Mo ensuite |

### KK et Stremio

Le 2026-12-29. Même film libre (Sintel, 129 Mo), même fichier, reçu des mêmes gens, tout vidé avant chaque essai. Cinq essais, la valeur du milieu.

| | KK avant | KK maintenant | Moteur de Stremio |
|---|---|---|---|
| Du clic à l'image | 2,0 s | 1,8 s | 7,5 s |
| Saut au milieu | 0,09 s | 0,08 s | 1,6 s |
| Arrêts | 0 | 0 | 0 |
| Mémoire | 517 Mo | 520 Mo | 435 Mo |
| Processeur | 0,2 % | 0,3 % | 0,9 % |

- Stremio est mesuré sans son interface : son moteur (`server.js`), avec le mpv et les réglages de KK. Sa vraie mémoire est donc plus haute.
- KK va plus vite surtout parce qu'il cherche la version pendant qu'on lit la fiche (3 s ici).
- Le temps du clic change beaucoup d'un essai à l'autre (0,5 à 3,4 s) : il dépend des gens qui partagent. L'écart entre « avant » et « maintenant » n'est pas une preuve.
- Garder les shaders de mpv sur le disque, lui, est prouvé : 0,48 s → 0,32 s jusqu'à la première image d'un fichier local, 0,53 s → 0,35 s en HDR (six essais). C'est dans `shaders/`, à côté des données.

## Le verre

Le calcul vient de [Glassloom](https://github.com/cloakyard/glassloom), réglé sur des captures du verre d'Apple ; la lecture de l'image sous le verre vient de [vetro](https://github.com/tuttarealstep/vetro) ; les ressorts, de [Liquid Glass UI](https://github.com/bilalgursen/liquid-glass) et [Backdrop](https://github.com/Kyant0/AndroidLiquidGlass).

Écart moyen avec les captures d'Apple (macOS 27.2, sombre), sur la même image, sur 255. Mesuré le 2026-12-28.

| | Sans verre | vetro d'origine | KK |
|---|---|---|---|
| Bouton sur photo, à l'intérieur | 27 | 65 | 4 |
| Bouton sur photo, le bord | 43 | 70 | 9 |
| Verre clair sur des bandes | 36 | 44 | 4 |
| Barre sur des bandes | 28 | 80 | 7 |

Un verre coûte 0,02 ms à la carte graphique (RTX 4060). Goutte, menu et interrupteur en même temps, sur l'écran à 360 Hz : 360 images par seconde, aucune ratée, 0,13 ms de travail par image.

Au-dessus de la vidéo, c'est Windows qui fait le flou (`vendor/gpui_renderer_d3d11/src/underlay.rs`), avec un fond noir opaque sous le tout : le bureau ne se voit jamais.

## HDR

L'écran passe en HDR seulement pour un film HDR, puis revient comme avant : la même règle que [MPC Video Renderer](https://github.com/Aleksoid1978/VideoRenderer). Une vidéo normale ne change jamais l'écran toute seule.

## Notes

- **Pourquoi c'est rapide** : la version est cherchée et ouverte pendant qu'on lit la fiche (`Core::get_ready`), le début et la fin du fichier sont demandés en même temps.
- **Ce qui reste est dehors** : la vitesse des gens qui partagent, et les addons. Un addon lent peut retarder une fiche jamais ouverte.
- **Pendant un film**, la mémoire sert surtout à garder 250 Mo de vidéo : reculer ne recharge rien.

## Quelle version est choisie

Réglage `playback.pick_first`, sur « picture » depuis le 2026-12-29 (`crates/film-core/src/playback/rank.rs`), dans l'ordre :

1. une langue demandée, pas un film filmé au cinéma, au moins 8 personnes ;
2. l'image : 4K HDR, 4K, 1080p HDR, 1080p... ;
3. pas plus lourd que le maximum (film 40 Go, épisode 15 Go), et 60 personnes pour chaque Mo/s de vidéo ;
4. le fichier le plus lourd. S'ils manquent tous de monde, celui qui en a le plus ;
5. à poids égal, celui qui n'a que la langue demandée. Un fichier avec d'autres langues en plus n'est pas moins beau : le lecteur prend la bonne voix.

La voix : celle choisie avant pour ce titre, sinon celles des réglages, sinon la langue d'origine. Si le fichier n'a que d'autres langues, KK en essaie deux autres.

Une 1080p choisie toute seule la dernière fois ne passe plus devant une 4K. Un match montre la liste de ses liens, sans curseur ; un lien sans image laisse la place au suivant. Si l'addon veut vérifier qu'une personne est là, KK ouvre sa page puis relance le match.

## Pas encore là

Trakt, Discord, manette, lancement avec Windows.
