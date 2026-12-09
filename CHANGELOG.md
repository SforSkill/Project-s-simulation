# Changelog

Toutes les versions de `Project-s-simulation`. Format : [Keep a Changelog](https://keepachangelog.com/fr/1.1.0/), versions [SemVer](https://semver.org/lang/fr/).

## [0.6.0](https://github.com/SforSkill/Project-s-simulation/compare/v0.5.0...v0.6.0) (2026-12-09)


### Features

* **lineups:** phase 4 smart lineup engine, video plan and CLI ([#19](https://github.com/SforSkill/Project-s-simulation/issues/19)) ([6f672f1](https://github.com/SforSkill/Project-s-simulation/commit/6f672f143035015dd42489478da99fe86a49de2e))
* **proto:** ClientMsg::Authenticate (ticket signé du Core) ([#16](https://github.com/SforSkill/Project-s-simulation/issues/16)) ([5327d81](https://github.com/SforSkill/Project-s-simulation/commit/5327d811eba28b583bd51721af7cf1f622f6b369))
* **replay:** Feed::playback (relecture d'un replay dans le jeu) ([56d68c9](https://github.com/SforSkill/Project-s-simulation/commit/56d68c908a8c222cf2af455b8b2f64436819a1cd))
* **replay:** Replay & Retry, checkpoints jouables, branches enregistrées, scénarios, moteur web ([1c4c8af](https://github.com/SforSkill/Project-s-simulation/commit/1c4c8afc11887a06cd82cddb523aab12d960d001))
* **replay:** Replay & Retry, checkpoints, branches enregistrées, scénarios, moteur web (wasm) ([e3814fa](https://github.com/SforSkill/Project-s-simulation/commit/e3814fa4de6e8c0c09b2a7a890e420391fce8f7c))
* **wasm:** Damage op, the server's damage rules for the website (X-P1-04) ([#20](https://github.com/SforSkill/Project-s-simulation/issues/20)) ([1a499a3](https://github.com/SforSkill/Project-s-simulation/commit/1a499a347eea62bee448157631b986ebb136df00))

## [0.5.0](https://github.com/SforSkill/Project-s-simulation/compare/v0.4.0...v0.5.0) (2026-12-04)


### ⚠ BREAKING CHANGES

* **proto:** GAME_PROTOCOL passe à 2 ; client et serveur doivent monter ensemble.

### Features

* **proto:** commandes d'entraînement sur le réseau (GAME_PROTOCOL 2) ([#13](https://github.com/SforSkill/Project-s-simulation/issues/13)) ([a08428a](https://github.com/SforSkill/Project-s-simulation/commit/a08428a0707b7a303b8caa42c7b21c6ef5e83fa2))


### Bug Fixes

* **lineup:** la robustesse ne retire plus les essais ratés du dénominateur ([#15](https://github.com/SforSkill/Project-s-simulation/issues/15)) ([152fa0e](https://github.com/SforSkill/Project-s-simulation/commit/152fa0ec2e7fae61efdb56d26338b59491e3ca12))

## [0.4.0](https://github.com/SforSkill/Project-s-simulation/compare/v0.3.1...v0.4.0) (2026-12-04)


### Features

* moteur de lineups, version WebAssembly, commandes d'entraînement et branchement de replays ([#11](https://github.com/SforSkill/Project-s-simulation/issues/11)) ([444ec40](https://github.com/SforSkill/Project-s-simulation/commit/444ec408d7496d9066da3ab1d33dd554f2c73984))

## [0.3.1](https://github.com/SforSkill/Project-s-simulation/compare/v0.3.0...v0.3.1) (2026-12-04)


### Bug Fixes

* **deps:** protocol v0.1.1 au lieu d'une révision épinglée ([8c64f7a](https://github.com/SforSkill/Project-s-simulation/commit/8c64f7abbd86be5178413a00aa336f8e02b740d5))
* **deps:** protocol v0.1.1 au lieu d'une révision épinglée ([8475c6a](https://github.com/SforSkill/Project-s-simulation/commit/8475c6a57ebf3465cf371c4c281b40257255d6d0))
* **sim:** calculs trigonométriques déterministes entre plateformes ([f713739](https://github.com/SforSkill/Project-s-simulation/commit/f7137392d204d244218455649b2f7db78ed2795b))
* **sim:** calculs trigonométriques déterministes entre plateformes ([dacbb94](https://github.com/SforSkill/Project-s-simulation/commit/dacbb9479d376d8228bf2b96859a7fd098eb225a))

## [0.3.0](https://github.com/SforSkill/Project-s-simulation/compare/v0.2.0...v0.3.0) (2026-12-01)


### Features

* **net:** drapeau d'entité INSPECTING (inspection d'arme visible) ([#4](https://github.com/SforSkill/Project-s-simulation/issues/4)) ([be00766](https://github.com/SforSkill/Project-s-simulation/commit/be00766a9815d0bd58704b667e68d6d472f00a57))

## [0.2.0](https://github.com/SforSkill/Project-s-simulation/compare/v0.1.0...v0.2.0) (2026-11-28)


### Features

* **bots:** visée humaine et imparfaite, sens du jeu ([12a3da0](https://github.com/SforSkill/Project-s-simulation/commit/12a3da07f0471315b7f5c882d49be0bc5b147a9d))
* **weapons:** récupération exponentielle + linéaire du recul ([#2](https://github.com/SforSkill/Project-s-simulation/issues/2)) ([3d5eb1c](https://github.com/SforSkill/Project-s-simulation/commit/3d5eb1cfcf7ce9a0c70c51da2c6199e71b916cd8))


### Bug Fixes

* **bots:** achats dans l'ordre des identifiants ([809ecac](https://github.com/SforSkill/Project-s-simulation/commit/809ecac839c7b79167135a6be7c86f311a6e0eb8))
* **bots:** nouvelle décision dès qu'une intention se termine ([7e27c94](https://github.com/SforSkill/Project-s-simulation/commit/7e27c9418e227d57abce639acedd44cdc678fced))


### Performance Improvements

* **nav:** A* à coût tactique, budget d'expansions et composantes ([045a073](https://github.com/SforSkill/Project-s-simulation/commit/045a073b4cd4c9009dc978f6a0ca2f209a8dbece))

## [Non publié]

### Ajouté
- Bots à visée humaine et sens du jeu (`ps-sim::bots`) : réglages `BotTuning` (`[bot]` : `mechanical_skill`, `tactical_intelligence`, `teamwork`, `aggressiveness`, `reaction_variability`, `human_error`, `personality_spread`) et préréglages, rôles, perception séparée de la vérité du monde (vision, ouïe, mémoire), tableau d'équipe, plans compétitifs, grenades, `Sim::set_bot_tuning`, `Sim::bot_debug`. Voir [`docs/bots.md`](docs/bots.md).
- `NavGraph::path_with_cost` : A* avec coût supplémentaire et budget d'expansions ; composantes connexes pour rejeter un chemin impossible.
- Banc `tests/bot_metrics.rs` et tests de garde (murs, fumée, flash, réaction, déterminisme compétitif).

### Corrigé
- Les bots encodent leurs changements de touches en événements dans le tick : le rechargement (R) et le zoom, détectés sur l'appui, ne se déclenchaient jamais.

## [0.1.0] - 2026-11-27

Première version, extraite de `SforSkill/Projet-S` (historique conservé). Comportement de gameplay inchangé.

### Modifié
- Crates renommées : `engine-core` → `ps-sim-core`, `engine-physics` → `ps-physics`, `engine-movement` → `ps-movement`, `engine-weapons` → `ps-weapons`, `engine-hitreg` → `ps-hitreg`, `game-rules` → `ps-rules`, `game-sim` → `ps-sim`.
- `proto`, `predict` et `record` passent de `game-sim` à la nouvelle crate `ps-sim-net` : `ps-sim` ne dépend plus du transport ni du conteneur de replay.
- Identifiants, `UserCmd`, ticks et angles viennent de `ps-types` (réexportés sous leurs anciens chemins).
- Recherche des données : `PS_CONTENT_DIR` (l'ancien `PROJET_S_DATA` reste lu) et dépôt voisin `Project-s-content/`.

### Déplacé
- Tests des valeurs livrées (catalogue d'armes, profils de règles) vers Project-s-content.
