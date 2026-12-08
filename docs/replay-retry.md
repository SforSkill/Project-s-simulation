# Replay & Retry, checkpoints, branches et scénarios

Tout repose sur le replay natif (`.psrp`, conteneur `ps-replay` v2 de Project-s-protocol) et sur la simulation déterministe. Il n'y a ni second moteur ni second format : un checkpoint, une branche, une reprise et une tentative de scénario sont des `.psrp`, avec une **origine** qui pointe vers leur parent.

## États natifs et états reconstruits

- `Recorder::step_sim` enregistre, toutes les 128 ticks (`STATE_HASH_EVERY`), le hash profond de l'état juste avant le pas (`deep_state_hash`).
- Ce hash couvre :
  - les joueurs (mouvement, vélocité, visée, inventaire, munitions, main et recul, flash, argent, statistiques, timers de pose et de désamorçage) ;
  - les grenades, fumigènes, feux et objets au sol ;
  - la bombe, l'état des règles (phase, round, timers, scores) ;
  - le flux pseudo-aléatoire caché (`Sim::hidden_state`).
- Chaque relecture compare son état à ces hashes : `play` (`ReplaySummary::state_checks`, `first_state_mismatch`), `Timeline::load` et le moteur du navigateur (`ps-sim-wasm`).
- Le test `reconstructed_states_match_the_native_ones` le vérifie, et vérifie qu'un en-tête falsifié (autre graine) est détecté.

## Checkpoints jouables

`Timeline::checkpoint(tick, slot, note)` écrit le replay coupé à `tick`, avec `Origin { kind: Checkpoint, parent_digest, parent_tick }`. Le charger re-simule ses entrées et reprend **exactement** à `tick` : même hash profond, donc mêmes positions, vélocités, santé, armure, inventaires, munitions, recul, effets, grenades en vol, objectifs, timers et générateur pseudo-aléatoire.

Pourquoi ne pas sérialiser l'état de la simulation dans un format à part :
- la re-simulation est exacte par construction, et les hashes profonds le vérifient ;
- elle est rapide : environ 15 000 ticks/s en natif, soit 117 fois le temps réel (mesure ci-dessous) ;
- un format d'état sérialisé serait un second format à maintenir à chaque changement de la simulation.

Un *snapshot visuel* (piste PSWR du site, `TickState` du moteur web) sert à dessiner. Il ne sert jamais à reprendre une partie.

## Replay & Retry (`retry`)

`Retry::start(timeline, RetryPlan { tick, slot, opponents })` part du curseur exact de `Timeline::at(tick)`. Il applique ensuite la passation (`SimInput::Control`, enregistrée comme toute entrée) :

| `Opponents` | Les autres humains enregistrés | Nature |
|---|---|---|
| `Recorded` (Ghost Replay) | rejouent leurs commandes, aveugles au changement | trajectoires historiques |
| `Reactive` (Reactive Bots) | passent à des bots du réglage du match, qui repartent de leur état | comportement adaptatif |
| `Behaviour` (Behaviour Simulation) | passent à des bots réglés sur leurs mesures (`BotTuning::from_measured` : temps de réaction, part des duels d'ouverture, taux de trade) | comportement adaptatif paramétré |

Les bots enregistrés continuent de décider : ils font partie de la simulation.

`Retry::step(live)` avance d'un tick avec la commande vivante du joueur repris. `Retry::finish(note)` écrit la reprise comme un replay (`Origin::Retry`), qui se relit seul jusqu'au même état. Le replay parent n'est jamais modifié (test `reactive_retry_hands_the_opponents_to_bots_and_replays_on_its_own`).

**Limite assumée** : aucun mode ne reproduit la réaction qu'aurait eue un humain à une action qui n'a jamais eu lieu. `Recorded` montre ce qu'il a fait. `Reactive` et `Behaviour` montrent ce que ferait un bot. Le résultat porte le nom du mode (`Opponents::label`).

## Ghost, branches et variations

- `ghost(timeline, slot, from, to, every)` donne les poses enregistrées d'un joueur, pour dessiner l'original à côté de la nouvelle tentative.
- `Timeline::record_branch(...)` fait comme `branch`, et écrit en plus la branche comme un replay qui se relit seul (`Origin::Branch`).
- `variations(timeline, plan, ticks, n, max_delay, seed, policy)` donne les Scenario Variations. La même reprise est jouée `n` fois, avec des changements contrôlés et reproductibles :
  - un délai d'action de 0 à `max_delay` ticks ;
  - pour les adversaires adaptatifs, une variation semée de leur habileté et de leur agressivité.

  Le résultat compte les issues : survie, éliminations, dégâts infligés et subis.

## Scénarios d'entraînement (`scenario`)

Un `Scenario` (JSON, version 1) est une situation jouable. Il est produit par le Scenario Generator de Project-s-analytics à partir des erreurs réelles. Il définit :
- la carte et la source (replay, tick, joueur, constat) ;
- la position, l'orientation et la posture ;
- l'équipement (`Loadout` : santé, armure, casque, armes) ;
- les adversaires : `Bot` avec un réglage, `Scripted` (des commandes enregistrées, par exemple le vrai mouvement de l'adversaire du match) ou `Still`, chacun avec un délai ;
- la durée, les conditions de réussite et les métriques évaluées ;
- la difficulté.

`Scenario::validate` vérifie la version, la carte, les armes, les limites, et qu'aucun acteur n'est dans un mur. `Run` joue un scénario tick par tick dans les règles `training`. La mise en place passe par des entrées de replay : `Join`, `Teleport`, `Loadout` (nouvelle entrée, refusée hors entraînement) et `Control`. Chaque tentative est donc un `.psrp` (`Origin::Scenario`) qui se relit au même état.

## Dans le navigateur (`ps-sim-wasm`)

C'est la même simulation, compilée en `wasm32-unknown-unknown`. `ps-sim-net` s'y construit sans sa fonctionnalité `net` (transport). L'interface est la même que celle de `ps-lineup-wasm` : `ps_buffer`, `ps_call`, réponse JSON.

| Opération | Entrée | Sortie |
|---|---|---|
| `Init` | fichiers de contenu verbatim | empreinte, cartes, armes (motifs de recul) |
| `ReplayLoad` | octets du `.psrp` | statut, origine, digest, fin |
| `ReplayFrames` | `{from, to, every}` | états exacts par tick, tirs (origine, direction, fin, impact, dégâts), événements, contrôles d'état natif |
| `ScenarioStart` / `ScenarioStep` | scénario / commandes de la page | état, tirs, événements, tentative |
| `ScenarioReplay` | — | la tentative en `.psrp` (base64) |
| `Recoil` | arme, nombre de balles | motif officiel, dispersion à l'arrêt et en course |
| `Sensitivity` | sensibilité, DPI, FOV | cm/360°, degrés par count, FOV |

La reconstruction est progressive : une image clé toutes les 10 s pendant l'avancée, au plus 400. Un retour en arrière repart de l'image clé la plus proche.

## Mesures

| Mesure | Valeur | Conditions |
|---|---|---|
| Reconstruction (moteur web, en natif) | 14 924 ticks/s, 117 fois le temps réel | match de 20 s, 6 joueurs, états tous les 4 ticks, build release, VPS 4 cœurs |
| Taille du moteur web | 1,22 Mo, 439 Ko en gzip | `wasm32-unknown-unknown`, release, sans debug |
| JSON des états | 1,66 Mo pour 20 s | états tous les 4 ticks, avec tirs et événements |

Le JSON est lourd : le site ne demande au moteur que la fenêtre affichée. Les pistes PSWR précalculées servent au survol rapide.

## Tests

| Fichier | Ce qu'il vérifie |
|---|---|
| `crates/ps-sim-net/tests/retry.rs` | états natifs, fichier interrompu, checkpoint exact, reprise identique avec les commandes enregistrées, bots réactifs et relecture seule, ghost, variations reproductibles, replay de branche |
| `crates/ps-sim-net/tests/scenario.rs` | validation, réussite et relecture d'une tentative, échec au temps, adversaires scriptés ou bots déterministes |
| `crates/ps-sim-net/tests/training.rs` | `Loadout` réservé à l'entraînement et rejoué |
| `crates/ps-sim-wasm/tests/engine.rs` | reconstruction (états natifs vérifiés, retour par image clé), scénario piloté, recul et sensibilité ; `bench_reconstruction` (ignoré) |
