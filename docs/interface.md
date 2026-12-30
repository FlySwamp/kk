# Construire une interface sur le backend

Le backend donne des données et des codes. Jamais de mots, de couleurs ni de mise en page.

- Contrat complet : [`openapi.json`](../openapi.json).
- Client d'exemple qui déroule les six scénarios : [`clients/typescript`](../clients/typescript/README.md).
- Les dates sont en millisecondes Unix. Les durées et positions sont en millisecondes.
- `/v1` ne fait que grandir : ignorez les champs et les valeurs que vous ne connaissez pas.
- Un `POST` renvoyé avec le même en-tête `Idempotency-Key` rend la première réponse et ne fait rien deux fois.

Les réponses ci-dessous viennent du programme en marche, avec un addon de démonstration. Elles sont raccourcies (`…`).

## Démarrer et se connecter

```bash
film-server --allow-origin http://localhost:5173
film-server token      # affiche le jeton à envoyer
```

- Adresse par défaut : `127.0.0.1:3456` (`--listen` pour changer). Une adresse visible sur le réseau demande `--allow-network`.
- Dossier des données : `--data-dir` (sinon `%LOCALAPPDATA%\film` ou `~/.local/share/film`). Donnez le même dossier à `token`.
- `--allow-origin` : obligatoire pour une page web. On peut le répéter. Sans lui, la réponse est `403 forbidden_origin`. Un programme qui n'envoie pas d'en-tête `Origin` (lecteur vidéo, script) n'en a pas besoin.
- Quand le serveur est prêt, il écrit sur la sortie standard `listening on http://127.0.0.1:3456`. Attendez cette ligne au lieu d'essayer en boucle. Les journaux vont sur la sortie d'erreur.
- Avec le port `0`, le système en choisit un libre : la ligne dit lequel.
- Un seul backend à la fois sur un même dossier de données.
- Installation et mise à jour : [`docs/installation.md`](installation.md).

Toutes les routes demandent `Authorization: Bearer <jeton>`, sauf `/v1/health` et `/v1/media/...`.

```
GET /v1/health
200 {"status":"ok","version":"0.1.0","uptime_ms":8}
```

### Les changements en direct : `GET /v1/events`

C'est un flux `text/event-stream`. `EventSource` ne sait pas envoyer l'en-tête `Authorization` : lisez le flux avec `fetch`.

```
data: {"type":"resync"}
```

Un événement ne porte pas les données. Il dit quoi recharger. Gardez le flux ouvert, et reconnectez-vous s'il se coupe.

| `type` | Champs | À recharger |
|---|---|---|
| `resync` | | Tout ce qui est à l'écran. C'est aussi le premier message. |
| `addons_changed` | | `/v1/addons`, `/v1/catalogs`, l'accueil |
| `accounts_changed` | | `/v1/accounts` |
| `settings_changed` | | `/v1/settings` |
| `library_changed` | | `/v1/library`, l'état du titre, l'accueil |
| `watching_changed` | `title_type`, `title_id` | `/v1/state/{type}/{id}`, `/v1/continue`, `/v1/history`, l'accueil |
| `new_episodes` | `title_type`, `title_id`, `video_id`, `count` | Une alerte, `/v1/calendar`, l'accueil |
| `content_updated` | `path` | La route `path` (`/v1/home`, `/v1/meta/...`, `/v1/catalogs/...`) |

## Les erreurs

Une seule forme :

```
401 {"code":"unauthorized","message":"send the header `Authorization: Bearer <token>`, see `film-s…","retryable":false,"request_id":"31b356e17b8c6abd2638d9911c03f376"}
```

- Choisissez vos mots d'après `code`. `message` est pour le développeur.
- `retryable: true` : la même demande peut marcher plus tard.
- `request_id` se retrouve dans les journaux.
- `/v1/play` ajoute `attempts` : chaque source essayée ou écartée, avec son `code`.

| `code` | HTTP | En clair |
|---|---|---|
| `invalid_request` | 400 | La demande est mal écrite. |
| `unauthorized` | 401 | Jeton absent ou faux, ou adresse de vidéo expirée. |
| `forbidden_origin` | 403 | Cette page web n'est pas autorisée. |
| `not_found` | 404 | Ça n'existe pas. |
| `too_large` | 413 | L'envoi est trop gros. |
| `upstream_timeout` | 504 | Le service extérieur n'a pas répondu à temps. |
| `upstream_unreachable` | 502 | Le service extérieur est injoignable. |
| `upstream_rate_limited` | 503 | Le service extérieur demande de ralentir. |
| `upstream_error` | 502 | Le service extérieur a répondu par une erreur. |
| `upstream_invalid` | 502 | La réponse du service est illisible. |
| `upstream_too_large` | 502 | La réponse du service est trop grosse. |
| `upstream_paused` | 503 | Trop d'échecs : on laisse ce service tranquille un moment. |
| `blocked_address` | 422 | Un addon donne un lien vers le réseau privé. |
| `addon_invalid` | 422 | Pas d'addon utilisable à ce lien. |
| `addon_needs_configuration` | 422 | Il faut régler l'addon sur son site, qui donne un autre lien. |
| `addon_needs_link` | 422 | Addon restauré : il faut redonner son lien. |
| `backup_damaged` | 422 | Sauvegarde abîmée. Rien n'a changé. |
| `account_key_invalid` | 422 | Le service refuse la clé. |
| `account_plan_insufficient` | 422 | L'abonnement est fini ou ne permet pas ça. |
| `account_limit_reached` | 422 | Une limite du compte est atteinte. |
| `debrid_missing` | 422 | C'est un torrent, sans compte debrid, et `playback.torrents_without_debrid` est coupé. |
| `not_cached` | 422 | Le service debrid n'a pas ce torrent prêt. |
| `nobody_shares` | 422 | Personne ne donne ce torrent en ce moment. |
| `file_not_found` | 422 | Le torrent ne contient pas clairement la vidéo voulue. |
| `source_refused` | 422 | Le service refuse cette source. |
| `source_unsupported` | 422 | Ce genre de source ne peut pas être lu. |
| `device_unsupported` | 422 | L'appareil a dit qu'il ne sait pas lire cette vidéo. |
| `wrong_episode` | 422 | Le nom du fichier annonce un autre épisode. |
| `hidden_by_settings` | 422 | Les réglages cachent cette source. |
| `link_dead` | 422 | L'adresse ne mène pas (ou plus) à une vidéo. |
| `no_sources` | 404 | Personne n'a cette vidéo sous une forme lisible. |
| `all_sources_failed` | 422 | Les meilleures sources ont été essayées, aucune ne marche. |
| `session_gone` | 404 | Lecture terminée ou backend redémarré : refaites `/v1/play`. |
| `storage_full` | 507 | Disque plein. Rien n'a changé. |
| `storage_corrupt` | 500 | Base abîmée (voir `film-server recover`). |
| `storage_error` | 500 | Erreur de la base. |
| `key_unavailable` | 500 | La clé qui protège les secrets manque ou est fausse. |
| `internal` | 500 | Panne imprévue. |

## 1. Ajouter un addon

```
POST /v1/addons   {"link":"http://127.0.0.1:64481/manifest.json"}
200 {"id":"6e2b…","position":0,"enabled":true,"name":"Demo","description":"Addon de démonstration",
     "version":"1.0.0","logo":null,"resources":["catalog","meta",…],"types":["series"],
     "needs_link":false,"problem":null,"added_at":1798436882497,"refreshed_at":1798436882497}
```

Un lien mort :

```
502 {"code":"upstream_unreachable","message":"127.0.0.1 cannot be reached","retryable":true,…}
```

- Le lien peut être en `https://`, `stremio://`, ou finir par `/configure`. Le même lien deux fois rend le même addon.
- Le backend ne rend jamais le lien : il contient souvent une clé.
- `PATCH /v1/addons/{id}` : `{"enabled":false}`, `{"position":0}` ou `{"link":"…"}`. `DELETE` supprime. `POST …/refresh` relit sa description.

## 2. Montrer l'accueil

```
GET /v1/home
200 {"rows":[{"id":"catalog:6e2b…:series:top","kind":"catalog","name":"Séries démo","because":null,
     "catalog":{"addon_id":"6e2b…","addon_name":"Demo","type":"series","id":"top"},
     "items":[{"title":{"type":"series","id":"demo:show","name":"La série démo","poster":null,
       "poster_shape":"poster",…},"action":null,"reason":null}]}]}
```

- `kind` : `continue`, `new_episodes`, `pick_titles`, `for_you`, `because`, `library`, `trending`, `catalog`. `name` est vide pour les rangées maison : c'est à vous de les nommer.
- `renamed` : le nom vient de l'utilisateur, à montrer tel quel. Sinon c'est celui de l'addon.
- `action` (rangées `continue` et `new_episodes`) : la vidéo à lancer. `reason` (`for_you`) : pourquoi c'est proposé. `because` : le titre de départ.
- `pick_titles` : on ne sait rien de l'utilisateur. Demandez ce qu'il aime, puis `PUT /v1/feedback/{type}/{id}` `{"value":"like"}`.
- Une rangée vide, cachée ou en panne n'est pas envoyée.
- **Rangées en retard** : la réponse n'attend pas plus de 3,5 s. La rangée lente continue en fond. L'événement `content_updated` avec `path: "/v1/home"` dit de recharger.

Déplacer, cacher, renommer. `GET /v1/home/rows` liste toutes les rangées possibles.

```
PATCH /v1/home/rows   [{"id":"catalog:6e2b…:series:top","position":0,"name":"Ma rangée"}]
200 [{"id":"catalog:6e2b…:series:top","kind":"catalog","name":"Ma rangée","hidden":false},
     {"id":"continue","kind":"continue","name":null,"hidden":false},…]
```

Un `name` vide remet le nom d'origine.

Aussi : `GET /v1/catalogs`, `GET /v1/catalogs/{addon}/{type}/{id}?genre=&search=&cursor=`, `GET /v1/search?q=&type=`. Le sport (type `sport`) a sa propre place : ni à l'accueil, ni dans une recherche sans `type=sport`.

### Les images d'un titre

| Champ | Largeur | Pour |
|---|---|---|
| `poster` | environ 500 px | une rangée |
| `poster_large` | environ 780 px | une fiche, un grand écran |
| `background_small` | 480 à 780 px | une carte, ou en attendant la grande |
| `background` | environ 1920 px | tout l'écran |
| `background_large` | originale, environ 1 Mo | un écran 4K |
| `logo` | environ 500 px | le nom du film, dessiné |

- Chacune peut être absente. Sans `poster_large` ou `background_large`, prenez la petite.
- Pas de `logo`, ou il ne charge pas : écrivez `name`. Pas de `poster` : à vous de dessiner une carte avec `name`.
- `poster_shape` donne la forme : `poster` (2:3), `landscape` (16:9), `square`.
- Les genres ont toujours le même nom (`Sci-Fi`, jamais `Science Fiction`), quel que soit l'addon.

## 3. Lancer

### À l'ouverture de la fiche

```
GET /v1/meta/series/demo%3Ashow
200 {"type":"series","id":"demo:show","name":"La série démo",…,"seasons":[{"number":1,"episode_count":3}],
     "episodes":[{"video_id":"demo:show:1","season":1,"episode":1,"name":"Épisode 1",…},…],
     "default_video_id":"demo:show","live":false}
```

Aussi, quand l'addon le dit : `cast`, `directors`, `writers`, `trailers` (YouTube), `awards`, `country`, `ended` (la série est finie), et `rating` sur 10 pour le titre et chaque épisode. `GET /v1/meta/{type}/{id}/more` ajoute les photos des acteurs et les titres proches.

Encodez les identifiants dans l'adresse (`:` devient `%3A`). Appelez les sources **dès que la fiche s'ouvre** (ou qu'un épisode est choisi) : `/v1/play` répond alors bien plus vite. Le backend le fait déjà tout seul quand vous demandez la fiche d'un film ou `/v1/state` d'une série (pour l'épisode proposé).

Deux façons :

- `GET /v1/streams/{type}/{video_id}` : flux, addon par addon. `asking`, puis `sources` ou `problem` pour chacun, puis `done`.
- `GET /v1/sources/{type}/{video_id}?title_id=…` : la même chose rangée. Attend 8 s au plus (`wait_ms`, 20000 max, 0 = ce qu'on a déjà).

```
data: {"type":"asking","addons":[{"id":"6e2b…","name":"Demo"}]}
data: {"type":"sources","addon_id":"6e2b…","addon_name":"Demo","sources":[{"id":"1e22…","kind":"direct",
       "name":"Demo 1080p","filename":"Demo.Show.S01E01.1080p.WEB-DL.mkv",
       "release":{"resolution":1080,"origin":"web_dl",…},…},…]}
data: {"type":"done"}
```

```
GET /v1/sources/series/demo%3Ashow%3A1?title_id=demo%3Ashow
200 {"complete":true,
     "choices":[{"language":"original","best_picture":"1e22…","lighter":"5d81…","smallest":"1e22…"}],
     "shelves":[{"id":"1080","height":1080,"hdr":false,"ready":1,"sources":[{"id":"1e22…",
       "languages":["original"],"ready":true,"recommended":true,"last_used":false,"problem":null,…}]},…],
     "filters":{"kinds":[{"value":"direct","count":2}],…},"hidden":0,"duplicates":0,"problems":[]}
```

- `choices` : trois choix simples par langue (meilleure image, plus léger, plus petit), trois langues au plus. Montrez ça d'abord.
- `shelves` : tous les fichiers, une étagère par qualité, la meilleure d'abord : `2160_hdr`, `2160`, `1080_hdr`, `1080`, `720`, `low` (moins que HD), `unknown`. Montrez les étagères fermées, avec `sources.length`, `ready` et les tailles.
- Une ligne dit tout sans lire le nom du fichier : `kind` (direct ou torrent), `height`, `hdr`, `origin`, `codec`, `audio`, `languages`, `size_bytes`, `seeders`, `ready`, `addon_names` (un même fichier donné par trois addons fait une ligne).
- `filters` : ce qu'on peut filtrer, avec le nombre de lignes. `hidden` : les lignes cachées par les réglages.
- `problem` sur une ligne : elle ne peut pas être lue pour l'instant (`debrid_missing`, par exemple).
- `complete: false` : des addons n'ont pas fini. Redemandez un peu plus tard.

**`title_id`** : le backend devine la série depuis `video_id` (`tt123:1:2` donne `tt123`, `kitsu:12:4` donne `kitsu:12`). Dans le doute, donnez-le, à `/v1/sources` comme à `/v1/play`.

### Le bouton Lecture

```
POST /v1/play   {"type":"series","video_id":"demo:show:1","title_id":"demo:show"}
200 {"session_id":"77f2…","url":"/v1/media/77f2…?pass=4039…","relayed":true,"format":"file",
     "size_bytes":6000000,"source":{…},"reasons":["best_resolution"],"failed":[],
     "resume":null,"tracks":{"audio":null,"subtitles":"off",…}}
```

- Pour jouer une version choisie : ajoutez `"source_id":"…"`. Alors, aucune autre n'est essayée.
- `device` dit ce que l'appareil sait lire : `{"max_height":1080,"hdr":[],"video":["h264","hevc"],"audio":["aac"]}`. Absent : tout.
- `url` : donnez-la au lecteur. Si elle commence par `/`, la vidéo passe par le backend : mettez l'adresse de l'API devant. Cette adresse n'a pas besoin du jeton et vaut un jour.
- `relayed` : le backend relaie et remplace seul un lien qui meurt. `"relay":true` l'impose.
- `format` : `file` ou `hls`.
- `failed` : les sources mieux placées qui n'ont pas marché.
- La réponse arrive dans le temps du réglage `playback.give_up_after` (15 s par défaut), 30 s de plus au pire pour un torrent sans debrid.
- La même demande dans les 5 s rend la même réponse (double clic).

**Torrent sans debrid** (`source.kind` vaut `torrent`) : la vidéo vient des gens qui la partagent, comme dans Stremio.

- Rien à faire de spécial : même `url`, avance et recul compris. Comptez 3 à 10 s avant l'image, montrez une attente.
- Pour expliquer une attente en pleine lecture :

```
GET /v1/sessions/{session}/torrent
200 {"people":12,"bytes_per_second":4454214,"downloaded_bytes":84669292,"size_bytes":2211705708}
```

- `404 not_found` : la vidéo ne vient pas d'un torrent partagé.
- Deux réglages : `playback.torrents_without_debrid` (tout couper) et `playback.torrents_give_back` (redonner aux autres pendant la lecture). Dites à l'utilisateur que ces gens voient son adresse Internet.

**Le lecteur n'arrive pas à lire** : rappelez `/v1/play` avec `exclude`. Gardez la liste et allongez-la à chaque échec.

```
POST /v1/play   {…,"exclude":["1e22…"]}              -> 200, la source 720p
POST /v1/play   {…,"exclude":["1e22…","5d81…"]}      -> 404 {"code":"no_sources",…}
```

**Reprendre** : `resume` n'est pas appliqué par le backend. C'est au lecteur d'aller à `resume.position_ms`. Si `resume.ask` est vrai, demandez d'abord.

```
200 {…,"reasons":["same_as_last_time"],"resume":{"position_ms":595000,"ask":false},
     "tracks":{"audio":"en","subtitles":"fr","audio_delay_ms":null,"subtitles_delay_ms":null}}
```

**Pistes** : appliquez `tracks` au lecteur. Quand l'utilisateur change la voix ou les sous-titres, enregistrez (`subtitles` : une langue, `off`, ou `foreign_parts` pour les passages en langue étrangère seulement). C'est gardé pour toute la série. Avant tout choix, `subtitles` vient des réglages.

```
PUT /v1/sessions/{session}/tracks   {"audio":"en","subtitles":"fr"}   -> 204
```

`tracks` remplace tout : renvoyez aussi les valeurs à garder.

## 4. Suivre

```
POST /v1/sessions/{session}/progress
{"n":2,"at_ms":600000,"position_ms":600000,"duration_ms":1200000,"state":"playing"}
200 {"position_ms":600000,"duration_ms":1200000,"watched_ms":600000,"finished":false}
```

**Quand envoyer** : toutes les 10 s, à chaque pause, reprise, saut et fin.

| Champ | Sens |
|---|---|
| `n` | 1, 2, 3… pour cette lecture. Un message renvoyé garde son numéro. Repart à 1 à chaque `/v1/play`. |
| `at_ms` | Temps écoulé depuis le début de la lecture, pauses comprises. Horloge qui ne recule jamais (`performance.now()`, pas l'heure du système). |
| `position_ms` | Où en est la vidéo. |
| `duration_ms` | 0 tant que le lecteur ne sait pas. |
| `state` | `playing`, `paused`, `ended` (arrivée au bout toute seule), `stopped`. |
| `speed` | 1 si absent. |
| `touched` | Vrai si l'utilisateur a fait quelque chose depuis le dernier message. |

**Un saut** : un message juste avant (ancienne position), un juste après (nouvelle). Ce qui est sauté ne compte pas comme vu. Un message en double, en retard ou dans le désordre ne fait pas de mal.

**Quitter le lecteur** : toujours appeler `stop`, avec le dernier message ou avec `{}`. La session est alors fermée.

```
POST /v1/sessions/{session}/stop   {"last":{"n":3,"at_ms":600000,"position_ms":600000,"duration_ms":1200000,"state":"playing"}}
200 {"position_ms":600000,"duration_ms":1200000,"watched_ms":600000,"finished":false}
```

**Ce que « vu » veut dire** (`finished`) : la lecture est arrivée à la fin **en jouant** (5 s avant le générique, sinon 90 %), après avoir vraiment regardé au moins 70 % jusque-là. Plusieurs soirées s'additionnent. Une vidéo de moins de 121 s ne compte jamais.

La reprise est proposée à partir de 30 s vues, 5 s avant l'endroit quitté.

Ensuite :

```
GET /v1/continue
200 [{"title":{…},"action":{"kind":"resume","video_id":"demo:show:1","season":1,"episode":1,
      "name":"Épisode 1","position_ms":595000,"duration_ms":1200000,…},"playing":false,"at":1798436882608}]

GET /v1/state/series/demo%3Ashow
200 {"action":{"kind":"next","video_id":"demo:show:2",…},"in_library":false,"feedback":null,
     "videos":[{"video_id":"demo:show:1","watched":true,"times":1,"resume_ms":null,…}]}
```

`action.kind` : `start`, `resume`, `next`, `again`. C'est ce que fait le bouton Lecture de la fiche.

Aussi : `PUT`/`DELETE /v1/watched/{type}/{id}` (`{}`, `{"season":1}` ou `{"video_id":"…"}` pour le `PUT`, en paramètres d'adresse pour le `DELETE`), `PUT`/`DELETE /v1/library/{type}/{id}`, `GET /v1/history`, `GET /v1/calendar`, `DELETE /v1/continue/{type}/{id}`.

## 5. Enchaîner

### Passer le résumé, l'intro, le générique

```
GET /v1/sessions/{session}/segments
200 [{"kind":"credits","start_ms":3431000,"end_ms":3500000,"skip":"button"}]
```

(Vraie réponse pour l'épisode 1 de la saison 1 de *Breaking Bad*. La liste peut être vide.)

| `skip` | Que faire quand la position entre dans la partie |
|---|---|
| `automatic` | Sauter à `end_ms`. Proposez « Annuler ». |
| `button` | Montrer un bouton tant qu'on est dedans. |
| `off` | Rien. (`after_credits`, la scène après le générique, est toujours `off`.) |

Demandez la liste au début de la lecture (le premier appel peut prendre quelques secondes). **Redemandez-la après un saut en arrière**, après avoir envoyé les messages du saut : une partie déjà passée n'est plus sautée toute seule, elle repasse en `button`. Redemandez aussi après `settings_changed`.

### L'épisode suivant

```
GET /v1/sessions/{session}/next
200 {"episode":{"video_id":"demo:show:2","season":1,"episode":2,"name":"Épisode 2",…},
     "show_at_ms":1170000,"countdown_ms":10000,"ask_still_watching":false,"ready":true}
```

- `episode` absent : film ou dernier épisode.
- `show_at_ms` : montrez la carte à partir de cette position. Absent tant que la durée n'est pas connue : redemandez après les premiers messages.
- `countdown_ms` : le temps avant que l'épisode parte seul. Absent : seulement au clic.
- `ask_still_watching` : demandez « Toujours là ? » avant de continuer.
- `ready` : la source est déjà trouvée. Le backend la cherche quelques minutes avant la fin.

Pour enchaîner : `stop` sur la session en cours, puis

```
POST /v1/play   {"type":"series","video_id":"demo:show:2","title_id":"demo:show","autoplay":true}
200 {…,"reasons":["prepared"],…}
```

`"autoplay": true` seulement quand l'épisode part **tout seul**. Si l'utilisateur clique, ne le mettez pas. C'est ce qui compte les épisodes enchaînés ; un message avec `touched: true` remet le compte à zéro.

## 6. Régler

```
GET /v1/settings/schema
200 [{"id":"playback.resume","group":"playback","kind":"choice","options":["always","ask","never"],"default":"always"},
     {"id":"playback.audio_languages","group":"playback","kind":"languages","max":5,"default":["en"]},…]
```

Construisez le menu à partir de cette liste. Les mots sont à vous. Un réglage inconnu doit s'afficher quand même ou être ignoré, sans planter.

| `kind` | Contrôle | Valeur |
|---|---|---|
| `toggle` | interrupteur | `true` / `false` |
| `choice` | liste (`options`) | un mot |
| `number` | curseur (`min`, `max`, `unit`) | entier. `zero_is_off` : 0 veut dire « sans limite » ou « jamais » |
| `languages` | liste ordonnée, `max` entrées | `["fr-FR","en","original"]` |
| `language` | une langue | `"en"` |

`group` : `playback`, `subtitles`, `home`, `accounts`, `advanced`.

```
GET /v1/settings
200 {"accounts.text_language":"en",…,"playback.resume":"always",…,"subtitles.languages":["fr","en"],…}

PATCH /v1/settings   {"playback.resume":"ask","playback.skip_intro":"automatic"}
200 {…tous les réglages…}

PATCH /v1/settings   {"playback.resume":"parfois"}
400 {"code":"invalid_request","message":"playback.resume must be one of always, ask, never",…}

PATCH /v1/settings   {"playback.resume":null}        remet la valeur d'origine
```

Une valeur fausse, et rien ne change.

### L'apparence : `client-state`

Le thème, la taille des affiches, la disposition : le backend ne les comprend pas, il les garde.

```
PUT /v1/client-state/kk/theme   {"posters":"large","zoom":1}   -> 204
GET /v1/client-state/kk/theme                                  -> 200 {"posters":"large","zoom":1}
```

`kk` est le nom de votre interface, `theme` la clé. N'importe quel JSON, 64 Ko au plus. Une clé absente donne `404 not_found`.

## Les sous-titres

```
GET /v1/sessions/{session}/subtitles
200 {"languages":[{"language":"fr","preferred":true,"items":[{"id":"7a8b…","language":"fr","name":"fr.srt",
     "addon_name":"Demo","matches_file":false,"sound_descriptions":false,
     "url":"/v1/media/77f2…/subtitles?pass=4aaa…"}]}],"problems":[]}
```

- Le premier de la première langue est le meilleur. `matches_file` : fait pour ce fichier, le calage devrait être bon.
- Les sous-titres **dans** la vidéo ne sont pas listés : le lecteur les connaît.
- `url` (sans jeton, à préfixer par l'adresse de l'API) rend du WebVTT en UTF-8 :

```
WEBVTT

00:00:01.000 --> 00:00:04.000
Bonjour.
```

- `&original=true` garde le format d'origine (utile pour les styles ASS).

## Importer depuis Stremio ou Nuvio

```
POST /v1/import/stremio   {"email":"…","password":"…"}     ou {"auth_key":"…"}
POST /v1/import/nuvio     {}                               ou {"folder":"…","profile":1}
200 {"watched":0,"in_progress":0,"listed":1,"addons":0,"addons_refused":[],"unknown_series":0}
```

- Rien du compte Stremio n'est gardé.
- Nuvio : le dossier est lu **sur la machine du backend**. Rien trouvé : `404 not_found`.
- `"addons": false` n'installe pas les addons. Recommencer n'ajoute que le nouveau.
- En ligne de commande : `film-server import-stremio`, `film-server import-nuvio`.

## La sauvegarde

```
POST /v1/backup
200  (content-disposition: attachment; filename="film-backup-2026-12-28.json")
{"format":"film-backup","version":1,…,"checksum":"7fb4…","content":"{…}"}

POST /v1/restore    (le fichier tel quel)
200 {"viewings":2,"titles_decided":2,"settings":1,"addons":1,"addons_without_link":0}
```

- **Gardez et renvoyez le fichier octet par octet. Ne le lisez pas en JSON pour le réécrire.** La somme de contrôle porte sur le texte exact : en JavaScript, `1.0` réécrit devient `1`, et la restauration répond `backup_damaged`. Utilisez `response.text()` ou `blob()`.
- La sauvegarde ne contient ni clé, ni jeton, ni lien d'addon. Les addons déjà installés restent. Les autres reviennent avec `needs_link` : redonnez le lien avec `PATCH /v1/addons/{id}`.
- La restauration **remplace** ce que l'utilisateur a fait.

## Le lecteur

But : reculer un peu ne doit jamais retélécharger. Le lecteur garde en mémoire ce qu'il a déjà lu. (Le backend garde aussi les 64 derniers Mio d'une vidéo relayée.)

### mpv

```
mpv --cache=yes --demuxer-max-bytes=150MiB --demuxer-max-back-bytes=100MiB \
    --demuxer-seekable-cache=yes --hr-seek=yes --start=595 "http://127.0.0.1:3456/v1/media/…?pass=…"
```

| Option | Pourquoi |
|---|---|
| `--cache=yes` | Active la mémoire tampon même si mpv croit la source rapide. |
| `--demuxer-max-bytes` | Taille de l'avance chargée. |
| `--demuxer-max-back-bytes` | Taille du passé gardé : c'est elle qui permet de reculer sans retélécharger. |
| `--demuxer-seekable-cache=yes` | Les sauts se font dans la mémoire quand c'est possible. |
| `--hr-seek=yes` | Sauts précis à la position demandée, pas à l'image clé voisine. |
| `--force-seekable=yes` | Seulement si le serveur ne sait pas donner un morceau : permet de sauter dans la mémoire. |

Ces options sont décrites dans la documentation officielle de mpv, [options.rst](https://github.com/mpv-player/mpv/blob/master/DOCS/man/options.rst) (cherchez le nom de l'option). `--start` prend des secondes : mettez-y `resume.position_ms / 1000`.

### ExoPlayer (Android)

```kotlin
val loadControl = DefaultLoadControl.Builder()
    // min, max, avant de démarrer, avant de redémarrer après un blocage (ms)
    .setBufferDurationsMs(50_000, 120_000, 2_500, 5_000)
    // garde 60 s derrière, à partir de l'image clé
    .setBackBuffer(60_000, true)
    .build()
val player = ExoPlayer.Builder(context).setLoadControl(loadControl).build()
```

| Réglage | Pourquoi |
|---|---|
| [`setBufferDurationsMs`](https://developer.android.com/reference/androidx/media3/exoplayer/DefaultLoadControl.Builder#setBufferDurationsMs(int,int,int,int)) | Combien charger d'avance, et combien avant de jouer. |
| [`setBackBuffer`](https://developer.android.com/reference/androidx/media3/exoplayer/DefaultLoadControl.Builder#setBackBuffer(int,boolean)) | Par défaut, rien n'est gardé derrière. `true` garde depuis l'image clé, sinon reculer recharge. |

La mémoire a une limite en octets : une vidéo 4K peut ne pas tenir 120 s d'avance. Voir [`setTargetBufferBytes`](https://developer.android.com/reference/androidx/media3/exoplayer/DefaultLoadControl.Builder#setTargetBufferBytes(int)).
