# Moteur de lineups (`ps-lineup`)

Recherche de lancers de grenades (« lineups ») qui atteignent une cible, avec
des repères de placement et de visée reproductibles par un humain, une
estimation de robustesse et un format d'export revalidable.

## Principe : aucune deuxième physique

`ps-lineup` n'a pas de physique propre. Il appelle les fonctions du serveur :

| Étape | Fonction native réutilisée |
|---|---|
| Position et vitesse au lâcher | `ps_sim::grenades::throw_params` |
| Pas de vol, rebonds, détonation | `ps_sim::grenades::Grenade::step` |
| Volume de fumée | `ps_sim::SmokeVolume::fill` / `contains` |
| Collisions, hitbox du joueur | `ps_physics::CollisionWorld::trace_box`, `box_in_solid` |
| Hauteur des yeux, hull | `ps_movement` (`hull_for`, `MovementConfig`) |
| Accessibilité | `NavGraph` du `Level` |

Le joueur en mouvement (course, saut, course + saut, phase 4) suit aussi le
code du serveur : `throw::release_state` rejoue `ps_movement::simulate_segment`
tick par tick avec les boutons du lancer, la vitesse de port de la grenade et
le relâchement au début du tick (`frac 0`), puis lit l'œil et la vitesse comme
`Sim::run_cmd`. `tests/fidelity.rs` couvre course, saut, course + saut, saut
accroupi, flash, molotov et HE, au bit près.

Seule la boucle de tick de `Sim::update_grenades` est recopiée
(`throw::simulate_at`) : même horloge (`thrown_at = tick * dt`), même test de
bornes (`bounds().expanded(512)`), même ordre des appels.
`tests/fidelity.rs` lance de vraies grenades dans un `Sim` (joueur humain,
boutons appuyés puis relâchés) et vérifie l'égalité **au bit près** du point
de détonation et de chaque position par tick, pour un lancer plein, mi-force,
lob et accroupi. Un changement de la physique qui casse cette égalité fait
échouer ces tests.

## Modules

| Module | Rôle |
|---|---|
| `world` | `LineupWorld` : carte construite (`Level`), configs grenades/fumée/mouvement/matériaux, `eye`, `can_stand`, `snap_to_floor`, `floors` (tous les sols d'une colonne), `reachable`, `route_from_spawn`, `callout` |
| `throw` | `ThrowSpec` (pieds, angles, posture, mode, **mouvement** `Motion`), `simulate`, `Trajectory` (avec le trajet du lanceur) |
| `instructions` | Étapes en français et en anglais (aller, se placer, viser, lancer) ; « aucun repère fiable » quand il n'y en a pas |
| `vision` | Analyse d'image des rendus réels : Harris, Shi-Tomasi, FAST-9, descripteur binaire orienté (type ORB), lignes, contraste, unicité, projection |
| `video` | Plan de caméra d'une vidéo (segments, overlays, chapitres) calculé depuis le record |
| `target` | `Target::Point` / `Target::Area`, `Effect`, couverture de fumée |
| `anchors` | Repères de position (coins, bouts de mur) et de visée (coins de brushes visibles) |
| `robust` | Monte Carlo, intervalle de Wilson, carte de tolérance angulaire |
| `score` | Scores 0..1, qualité pondérée, front de Pareto |
| `search` | Recherche hiérarchique parallèle avec budget, annulation, progression |
| `export` | `LineupRecord` adressé par contenu, dépendances hachées, revalidation, commandes console |

## Algorithmes

### Repères de position

Échantillonnage de la zone (pas `spacing`). Pour chaque point où le joueur
tient debout, la vraie hitbox est tracée (`trace_box`) dans les 4 directions
des axes jusqu'à 64 unités :

- **Coin** : deux contacts perpendiculaires ; la position est la hitbox
  plaquée dans les deux murs (exacte au 1/32 près). Tolérance supposée 1 u.
- **Bout de mur** : un contact, et le mur s'arrête dans la direction de
  glissement (trace décalée de `hw` qui ne touche plus). Position :
  `bord + signe × (hw − 0,5)`. Tolérance supposée 4 u.
- **Niche** : renfoncement d'au plus 4 largeurs de joueur, fermé sur trois côtés.
- **Libre** : position sans repère, complétée par une suite de Halton.
  Tolérance supposée 12 u.

Chaque repère indique aussi l'objet touché (`Feature` : mur, pilier, caisse,
obstacle), les surfaces de contact, la stabilité et un score
(`position_anchor_score` : coin > niche > bout de mur > libre, −0,1 accroupi,
+0,05 caisse ou pilier). Toute une carte est balayée par colonne : `floors`
descend sous les solides (le *clip* de toit des cartes livrées, les étages),
au lieu de s'arrêter au premier. Avant ce correctif, une recherche sur toute
la carte commençait dans le clip et ne trouvait **aucun** repère (audit du
2026-12-04 : « ps_citadel : 0 solution ancrée »).

Chaque repère donne des étapes de placement en français (« Colle-toi au mur
devant toi… », `PlacementStep::fr`).

### Repères de visée

Candidats calculés une fois par carte (`candidates`, mis en cache) :

- **coins convexes** des brushes visibles et bloquants ;
- **coins concaves** (intersection de deux murs et du sol ou du plafond) ;
- **jointures de matériaux** (béton contre brique, bois contre métal…), là
  où deux brushes de matériaux différents se touchent à plat.

Pour une position, un candidat est retenu s'il est vu en ligne directe
(`trace_ray`), puis noté :

- contraste de Michelson entre les luminances des matériaux (couleurs de
  rendu de `materials.toml`, Rec. 709) ;
- taille apparente aux résolutions courantes, FOV 84° en 4:3 (Hor+),
  minimum 6 px (`screen_compat`) ;
- unicité : un autre candidat à moins de 2° compte 1, un candidat de même
  nature et même matériau à moins de 10° compte 0,25 ;
- stabilité : pas d'ombre ni d'objet mobile dans la simulation, un coin vaut
  mieux qu'une jointure.

Le **Landmark Quality Score** combine ces critères. La simulation ne connaît
ni décalques ni props décoratifs du client : ils ne sont jamais décrits comme
repères. La vérification visuelle se fait sur les **rendus réels** du client
(`ps-lineup vision`, module `vision`) : Harris, Shi-Tomasi, FAST, contraste,
unicité locale (NCC) et stabilité entre résolutions et réglages.

### Recherche

Pour chaque position × posture × mode de lancer :

1. **Passe grossière** : chaque repère de visée dans la fenêtre de yaw est
   visé exactement (lineup « sur repère »), puis grille de 4° (pitch −45..85,
   yaw = direction de la cible ± `yaw_window`).
2. **Raffinement** des meilleurs départs par recherche compass (pas de 2° à
   0,02°) sur l'objectif `distance` (+ `(1 − couverture) × taille` pour une
   zone, + 100 000 sans détonation).
3. **Pré-classement, déduplication** (même point d'arrivée, même placement).
4. **Monte Carlo** sur les candidats retenus.
5. **Classement** par qualité, marquage du front de Pareto.

Modes (`SearchMode`) : position fixe, zone de départ, **plusieurs positions**,
zone cible étendue, repères obligatoires (`anchored_only`,
`required_landmark`), **inverse** (depuis la cible, positions accessibles à
`max_distance`), depuis un replay (`ps-lineup replay` → `Positions`),
multicritère (profils `Profile` et Pareto). Les mouvements (`motions`) sont
essayés pour chaque position. Un cache de simulations (`EvalCache`, clé
FNV de la spec et de la cible) sert entre deux recherches. Une borne de
portée (`max_reach`) écarte sans simuler les positions trop loin. Une
réserve de budget (2 × solutions × (essais + 1), au plus la moitié) garde
les simulations du Monte Carlo des finalistes.

`anchored_only` (mode E du cahier des charges) ne garde que les positions sur
repère visées exactement sur un repère : lineup reproductible sans réglage.
Parallélisme par `std::thread::scope`, budget et annulation par compteurs
atomiques ; résultat déterministe à requête égale (testé).

### Robustesse

Erreur humaine (`ErrorModel`) : position horizontale σ = tolérance du
repère, yaw σ = 0,25° avec repère de visée, 1° sans, pitch σ séparé
(optionnel), timing σ (16 ms pour un saut, 40 ms pour une course),
probabilité de se tromper de posture (`stance_slip`) ou de mode de lancer
(`mode_slip`), 1 % chacune. Chaque essai est re-simulé
nativement. Une position perturbée qui quitte le sol (au-delà d'un rebord) ou
où le joueur ne tient pas compte comme un **échec** : il ne lance pas d'où il
faut. Une position dans un mur est physiquement impossible : elle est comptée
à part (`invalid`), hors du dénominateur, et signalée. Taux de
succès avec intervalle de Wilson à 95 %, arrêt dès que la largeur passe sous
le seuil (au moins 32 essais). `tolerance_map` donne la grille yaw × pitch de
succès et les tolérances contiguës. `spread` est l'écart quadratique moyen des
arrivées autour de l'arrivée nominale.

`sensitivity` mesure, axe par axe (X, Y, Z, yaw, pitch, timing), l'écart
maximal qui garde le lancer valide (pas fixe puis dichotomie) ; l'axe le plus
étroit est `weakest`.

`calibrate` estime le modèle d'erreur à partir de tentatives humaines
réelles (`Attempt` : écart de position, d'angle, de timing). Il faut au moins
`MIN_CALIBRATION_ATTEMPTS` (200) tentatives. Aucune donnée n'existe encore :
le modèle par défaut reste une hypothèse.

### Scores

Dix critères (`Scores`) : effet, robustesse, position, visée, exécution,
précision, mémorisation, accessibilité, temps, difficulté. Les contraintes
dures passent avant (lancer valide, position tenable et accessible). Poids
configurables (`QualityWeights`, normalisés) et profils `Balanced`,
`Reproducible`, `Precise`, `Fast`. Un lineup plus facile mais un peu moins
précis peut passer devant (test `easier_lineup_beats_slightly_more_accurate_one`).

Difficulté estimée (`Difficulty::estimate`) : charge de mémorisation (étapes,
repère exact ou non, posture, mode, mouvement) et exécution du mouvement ;
niveaux Facile < 0,25 ≤ Moyen < 0,45 ≤ Difficile < 0,65 ≤ Expert. La
difficulté observée remplace l'estimation à partir de
`MIN_OBSERVED_ATTEMPTS` (20) tentatives.

## Hypothèses non calibrées

Ces valeurs sont des **hypothèses** : aucune mesure humaine n'existe encore.

- Tolérances de placement 1 / 4 / 12 u, erreurs angulaires 0,25° / 1°,
  timing 16 / 40 ms, erreurs de posture et de mode 1 %.
- Poids de qualité et seuils de difficulté.
- Couverture de fumée : fumée pleinement étendue (`expand_time + 0,05 s`),
  échantillonnage d'environ 512 points, points dans le solide ignorés.

Calibration prévue : tests de reproduction (joueurs qui refont un lineup via
les commandes console), puis remplacement de `ErrorModel` par les écarts
mesurés.

## Limites

- Matériaux ignorés par la physique : les grenades natives utilisent une
  élasticité unique (les matériaux servent aux repères et au rendu).
- Repères de visée : géométrie et matériaux de la carte ; ni décalques ni
  props décoratifs (client seulement). La vérification visuelle demande des
  rendus réels.
- Les taux de robustesse sont **simulés** avec un modèle d'erreur non
  calibré : ce ne sont pas des garanties de réussite humaine.
- Le Monte Carlo ne perturbe pas la course elle-même (direction, durée),
  seulement le timing du relâchement.

## Problème connu de la simulation

`UserCmd::segments` initialise `prev_buttons` du premier segment avec
`buttons_start`. Un relâchement codé en changeant seulement `buttons_start`
(sans `ButtonEvent`) donne donc `prev = 0` et la force retombe sur 1,0 : tout
lancer devient un lancer plein. Le client doit envoyer le relâchement comme
une transition (`ButtonEvent`) ; les tests de fidélité le font. À vérifier
côté client et à corriger dans `segments` (prendre les boutons du tick
précédent) si besoin.

## Format d'export

`LineupRecord` (schéma 2), sérialisable en RON/JSON :

- `id` : FNV-1a 64 de la spec et des hashes de collision et de physique ;
- `spec`, `target`, `position`, `placement`, `crosshair`, `end`,
  `flight_time`, `robustness`, `scores`, `status` ;
- `deps` : carte, version, hash de collision, hash des configs physiques,
  version de la simulation, hash d'apparence (matériaux).
- Schéma 2 : `instructions`, `difficulty`, `callout`, `target_callout`,
  `route` (depuis le spawn), `path` (une position tous les 8 ticks),
  `bounces`, `thrower` (trajet du lanceur pendant le mouvement).

`revalidate_report` détaille ce qui a changé (`changed`), pourquoi
(`reasons`), la nouvelle arrivée, la nouvelle robustesse, si la position et
le repère tiennent toujours et si la vidéo est à régénérer (`video_stale`).
`replacement_request` prépare les recherches de remplacement (même position
d'abord, puis inverse). `pregeneration_targets` donne les cibles d'une
nouvelle carte (centre des sites, callouts).

Doublons (`similarity`, `classify`) : écarts de position, de visée, de
trajectoire (rééchantillonnée en 32 points par longueur d'arc) et d'effet.
Doublon : < 8 u, < 0,75°, trajectoire < 16 u, même exécution. Variante :
même effet (arrivées à moins de 64 u) mais autre placement, repère ou
exécution, à garder.

`revalidate` :

| Statut | Condition |
|---|---|
| `Valid` | dépendances identiques, ou re-simulation valide, repère toujours présent et arrivée à moins de 2 u de l'ancienne |
| `Modified` | toujours valide mais l'arrivée a bougé de plus de 2 u |
| `ToRevalidate` | toujours valide mais le repère de visée a disparu ou bougé |
| `Incompatible` | autre carte, position plus tenable, ou cible plus atteinte |

## Commandes d'entraînement

`LineupRecord::commands` (et `export::console_commands`) produit ce qui
suit ; `load_commands` le fait précéder de `lineup_load <id>` :

```
setpos x y z
setang pitch yaw 0
setstance standing|crouched
```

- Les nombres sont écrits avec le texte le plus court qui se relit en le même `f32`, sans arrondi : la commande reproduit le lineup au bit près.
- Conventions :
  - `setpos` donne les pieds du joueur (bas du hull) ;
  - yaw 0 = −Z, pitch positif vers le haut, roulis toujours 0 ;
  - `getpos` affiche le bloc de la position courante.

### Côté simulation (implémenté, testé)

- `ps_sim::training::TrainingCmd::parse` lit une ligne et `Teleport::parse_block` un bloc entier.
  - Usage expliqué en cas d'erreur.
  - NaN et infinis refusés.
  - Un roulis non nul est refusé.
- `Sim::training_teleport` applique la position de façon autoritaire. Il refuse :
  - hors du mode de règles `training` ;
  - pour un bot ou une cible ;
  - pour un joueur mort ;
  - hors des bornes de la carte ;
  - pour une valeur non finie ;
  - là où le hull du joueur est dans un solide.
- La vue est normalisée et la vitesse remise à zéro. `last_cmd` garde la nouvelle visée, pour le cas d'une commande perdue.
- La compensation de latence reçoit une pose `teleported`, qui n'est jamais interpolée à travers le saut.
- Phase 4 (`TrainingCmd`) : `getpos_exact` (pieds, collider, caméra, avec
  les bits hexadécimaux des `f32`), `getang`, `lookat x y z` (vise un point
  depuis l'œil du moteur), `getlookat`, `getstate`, `setvelocity x y z`
  (limitée à `max_velocity`), `give <arme>` (limites de grenades
  respectées), `reset_round` (grenades, fumées, feux et armes au sol
  retirés, joueur soigné et rechargé), `reset_position`. `setvelocity`,
  `give` et `reset_round` passent par `SimInput::Training` (rejoués).
  Pieds = bas du hull ; collider = centre du hull ; caméra = pieds + hauteur
  des yeux (debout ou accroupi).
- La commande passe par `SimInput::Teleport` : un replay la reproduit. Un replay qui en contient n'est pas lisible par une simulation antérieure, qui le refuse proprement.
- Tests :
  - `ps-sim` : aller-retour exact du texte, erreurs du parseur ;
  - `ps-sim-net/tests/training.rs` : refus hors entraînement, replay identique au hash près ;
  - `ps-lineup/tests/training.rs` : le bloc texte d'un lineup, appliqué dans un vrai match d'entraînement, détone **au bit près** là où le moteur l'avait prédit (lancer complet debout, lob accroupi) ; refus dans un mur, hors carte, NaN, bot.

### Protocole (`GAME_PROTOCOL` 2)

Défini ici dans `ps-sim-net::proto`, appliqué par le serveur et le client :

1. `ClientMsg::Training(ligne)` : une ligne de console (`setpos`, `setang`, `setstance`, `getpos`) d'au plus `TRAINING_LINE_MAX` (256) octets.
2. Le serveur impose le slot de la connexion (jamais un slot annoncé par le client) et n'accepte que dans une session `training`. Il limite le débit par joueur et tronque le texte fautif renvoyé dans un `Notice`.
3. Il appelle `Recorder::input` uniquement après un `apply` réussi, au même tick, entre deux `step`. Un refus enregistré rendrait le replay illisible.
4. Après une commande acceptée, `ServerMsg::Placement(Teleport)` (lu par `Sim::training_placement`) recale la prédiction et la vue du client. Sinon les commandes en attente écrasent l'angle au tick suivant. `getpos` répond par un `Notice` contenant le bloc de `Teleport::console`.
5. Le serveur trace la commande (slot, tick), sans donnée personnelle.

Les variantes sont ajoutées en dernier : les étiquettes postcard du protocole 1 ne bougent pas (test `training_messages_are_appended`), mais un client 1 est refusé par la vérification de version du `Join`.

## Moteur dans le navigateur (`ps-lineup-wasm`)

- Le même code que le moteur natif, compilé en `wasm32-unknown-unknown`. Il n'y a ni second moteur ni dépendance JavaScript.
- Interface :
  - le module exporte `ps_buffer(len)`, `ps_call(op)`, `ps_output_ptr()` et `ps_output_len()` ;
  - les requêtes et les réponses sont en JSON ;
  - les `u64` sont transmis en hexadécimal.
- Opérations :
  - `0` Init : données de jeu en texte, toutes les cartes, pour que l'empreinte corresponde ;
  - `1` Simulate ;
  - `2` Search : un seul thread ; requête validée par `SearchRequest::validate`, nombres finis et travail borné ;
  - `3` Record ;
  - `4` Revalidate ;
  - `5` Floor ;
  - `6` Sensitivity, `7` Anchors (position et visée dans une zone),
    `8` Report (revalidation détaillée), `9` Similarity, `10` Tolerance
    (grille bornée), `11` Callouts.
- Le moteur garde un cache de simulations entre deux recherches.
- Une erreur revient en `{"error": ...}` avec le code 1, et le chargeur JS la lève en exception.
- Une requête de plus de `MAX_INPUT` (64 Mio) est refusée sans allocation.
- Après un trap (panic Rust), l'instance est inutilisable : le JS doit la recréer.
- Fichiers :
  - `js/ps-lineup.mjs` : chargeur sans dépendance ;
  - `js/check.mjs` : exécute le vrai `.wasm` sous Node sur les requêtes de `examples/reference.rs` et compare les réponses **octet par octet** à celles du moteur natif. Seul `elapsed_ms` diffère, car il n'y a pas d'horloge en wasm32.

```sh
cargo build --release -p ps-lineup-wasm --target wasm32-unknown-unknown
cargo run --release -p ps-lineup-wasm --example reference -- ps_citadel > reference.json
node crates/ps-lineup-wasm/js/check.mjs target/wasm32-unknown-unknown/release/ps_lineup_wasm.wasm ../Project-s-content reference.json
```

Mesure sous Node 24, avec la recherche de `examples/reference.rs` (zone de ±256 u, budget 40 000) : 37 981 simulations en 905 ms, résultat identique au natif. Le `.wasm` pèse 7,2 Mo avec les informations de débogage. Il n'est pas encore réduit (`wasm-opt`, sans debuginfo) et pas encore branché dans le site.
## Ligne de commande (`ps-lineup-cli`)

Binaire `ps-lineup`, JSON en entrée et en sortie, même code que le serveur et
le navigateur. Il ne tourne jamais sur un serveur compétitif.

| Commande | Rôle |
|---|---|
| `search --map M --request r.json [--records]` | Recherche ; seuls `kind`, `target`, `mode` sont obligatoires |
| `revalidate --records recs.json [--trials N] [--replace BUDGET]` | Revalidation après un patch, propositions de remplacement |
| `pregenerate --map M [--kinds …] [--budget N]` | Brouillons pour une nouvelle carte, à valider par les map designers |
| `replay --replay f.psr [--slot N]` | Lancers d'un replay, réimportés et vérifiés (`import_error`) |
| `anchors --map M` | Repères de position et candidats de visée d'une carte |
| `video-plan --record r.json [--cut full\|short]` | Plan de caméra pour le rendu |
| `video-check --record r.json` | Fidélité : la trajectoire de la vidéo contre un vrai `Sim` aux boutons |
| `vision --record r.json --capture a.png,b.png` | Vérification du repère sur des rendus réels |
| `bench [--maps …] [--budget N]` | Mesures par carte |

Tests (`crates/ps-lineup-cli/tests/cli.rs`) : un entraînement enregistré avec
un lancer immobile et un lancer sauté est réimporté exactement (écart de
première position < 0,001 u, même point de détonation).

## Mesures (phase 4, 2026-12-08)

Machine : 4 cœurs virtuels Intel Haswell, `--release`, contenu v0.6.1.

Repères (`ps-lineup anchors`, debout, pas 32 u) :

| Carte | Repères de position (coin / niche / bout de mur) | Candidats de visée (convexe / concave / jointure) |
|---|---|---|
| de_foundry | 238 (76 / 16 / 146) | 622 (222 / 390 / 10) |
| de_kovna | 163 (42 / 7 / 114) | 453 (174 / 261 / 18) |
| ps_citadel | 121 (45 / 6 / 70) | 271 (90 / 173 / 8) |
| aim_redline_ps | 162 (48 / 0 / 114) | 396 (164 / 224 / 8) |

Recherche inverse d'une fumée vers le centre du premier site (rayon 128 u,
budget 200 000, 4 threads, `ps-lineup bench`) :

| Carte | Durée | Simulations | Simulations/s | Solutions | Entièrement ancrées | Meilleure qualité | Robustesse simulée |
|---|---|---|---|---|---|---|---|
| de_foundry | 3,75 s | 181 680 | 48 500 | 10 | 3 | 0,82 | 1,00 |
| de_kovna | 3,87 s | 198 462 | 51 300 | 10 | 10 | 0,81 | 1,00 |
| ps_citadel | 3,72 s | 189 113 | 50 900 | 10 | 10 | 0,85 | 0,94 |
| aim_redline_ps | 3,95 s | 197 942 | 50 200 | 10 | 3 | 0,78 | 1,00 |

Fidélité (`ps-lineup video-check`) sur des records de de_foundry : deux
lancers immobiles (219 et 151 ticks) et deux lancers sautés (314 et
602 ticks), trajectoire identique au bit près à celle d'un `Sim` complet.

### Mesures de la phase 3

Machine : Intel Core i5-13600KF (20 threads), `--release`, contenu
`Project-s-content` v0.1.0, carte `ps_citadel` (50 brushes, 7 376 nœuds de
navigation) :

| Mesure | Valeur |
|---|---|
| Construction du niveau | 9 ms |
| Simulation d'un lancer (1 thread) | ≈ 61 000 lancers/s (428 ticks en moyenne) |
| Recherche zone 512 × 512 vers le site A, couverture ≥ 30 % | 154 508 simulations en 0,32 s, 10 solutions |
| Meilleure solution | qualité 0,38, couverture 0,60, robustesse 0,42 [0,35..0,49] sur 200 essais |
| `anchored_only` sur la même zone | 0 repère de position, 0 solution |

Reproduire :

```sh
PS_CONTENT_DIR=../Project-s-content cargo run --release -p ps-lineup --example lineup_bench -- ps_citadel
```
