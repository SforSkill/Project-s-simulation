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
| `world` | `LineupWorld` : carte construite (`Level`), configs grenades/fumée/mouvement, `eye`, `can_stand`, `snap_to_floor`, `reachable` |
| `throw` | `ThrowSpec` (pieds, angles, posture, mode), `simulate`, `Trajectory` |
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
- **Libre** : position sans repère, complétée par une suite de Halton.
  Tolérance supposée 12 u.

Chaque repère donne des étapes de placement en français (« Colle-toi au mur
devant toi… », `PlacementStep::fr`).

### Repères de visée

Coins convexes des brushes `visible` et `blocks_bullets`, vus en ligne
directe depuis l'œil (`trace_ray`). Unicité = 1 / (1 + nombre de repères à
moins de 2°), score = 0,6 × unicité + 0,4 × proximité. Les textures et décors
ne sont pas connus de la simulation : pas de repère de texture.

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

`anchored_only` (mode E du cahier des charges) ne garde que les positions sur
repère visées exactement sur un repère : lineup reproductible sans réglage.
Parallélisme par `std::thread::scope`, budget et annulation par compteurs
atomiques ; résultat déterministe à requête égale (testé).

### Robustesse

Erreur humaine gaussienne : position horizontale σ = tolérance du repère,
angles σ = 0,25° avec repère de visée, 1° sans. Chaque essai est re-simulé
nativement. Une position perturbée qui quitte le sol (au-delà d'un rebord) ou
où le joueur ne tient pas compte comme un **échec** : il ne lance pas d'où il
faut. Une position dans un mur est physiquement impossible : elle est comptée
à part (`invalid`), hors du dénominateur, et signalée. Taux de
succès avec intervalle de Wilson à 95 %, arrêt dès que la largeur passe sous
le seuil (au moins 32 essais). `tolerance_map` donne la grille yaw × pitch de
succès et les tolérances contiguës.

### Scores

`quality = 0,25 effet + 0,25 robustesse + 0,20 position + 0,20 visée + 0,10
exécution` (poids `QualityWeights`, normalisés). Lob/mi-force et accroupi
coûtent un peu en exécution.

## Hypothèses non calibrées

Ces valeurs sont des **hypothèses** : aucune mesure humaine n'existe encore.

- Tolérances de placement 1 / 4 / 12 u, erreurs angulaires 0,25° / 1°.
- Poids de qualité 25/25/20/20/10.
- Couverture de fumée : fumée pleinement étendue (`expand_time + 0,05 s`),
  échantillonnage d'environ 512 points, points dans le solide ignorés.

Calibration prévue : tests de reproduction (joueurs qui refont un lineup via
les commandes console), puis remplacement de `ErrorModel` par les écarts
mesurés.

## Limites

- Joueur immobile seulement : pas de lancer en courant ni sauté.
- Matériaux ignorés : les grenades natives utilisent une élasticité unique.
- Repères de visée géométriques uniquement (pas de textures ni de props).
- Sur une vraie carte, les zones sans murs proches n'ont aucun repère de
  position ; `anchored_only` peut alors ne rien trouver (constaté sur
  `ps_citadel`, voir mesures).

## Problème connu de la simulation

`UserCmd::segments` initialise `prev_buttons` du premier segment avec
`buttons_start`. Un relâchement codé en changeant seulement `buttons_start`
(sans `ButtonEvent`) donne donc `prev = 0` et la force retombe sur 1,0 : tout
lancer devient un lancer plein. Le client doit envoyer le relâchement comme
une transition (`ButtonEvent`) ; les tests de fidélité le font. À vérifier
côté client et à corriger dans `segments` (prendre les boutons du tick
précédent) si besoin.

## Format d'export

`LineupRecord` (schéma 1), sérialisable en RON/JSON :

- `id` : FNV-1a 64 de la spec et des hashes de collision et de physique ;
- `spec`, `target`, `position`, `placement`, `crosshair`, `end`,
  `flight_time`, `robustness`, `scores`, `status` ;
- `deps` : carte, version, hash de collision, hash des configs physiques,
  version de la simulation.

`revalidate` :

| Statut | Condition |
|---|---|
| `Valid` | dépendances identiques, ou re-simulation valide, repère toujours présent et arrivée à moins de 2 u de l'ancienne |
| `Modified` | toujours valide mais l'arrivée a bougé de plus de 2 u |
| `ToRevalidate` | toujours valide mais le repère de visée a disparu ou bougé |
| `Incompatible` | autre carte, position plus tenable, ou cible plus atteinte |

## Commandes d'entraînement

`LineupRecord::commands` (et `export::console_commands`) produit :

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
  - `4` Revalidate.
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
## Mesures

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
