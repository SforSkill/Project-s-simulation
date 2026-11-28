# Changelog

Toutes les versions de `Project-s-simulation`. Format : [Keep a Changelog](https://keepachangelog.com/fr/1.1.0/), versions [SemVer](https://semver.org/lang/fr/).

## [Non publié]

### Ajouté
- Bots à visée humaine et sens du jeu (`ps-sim::bots`) : réglages `BotTuning` (`[bots]` : `mechanical_skill`, `tactical_intelligence`, `teamwork`, `aggressiveness`, `reaction_variability`, `human_error`, `personality_spread`) et préréglages, rôles, perception séparée de la vérité du monde (vision, ouïe, mémoire), tableau d'équipe, plans compétitifs, grenades, `Sim::set_bot_tuning`, `Sim::bot_debug`. Voir [`docs/bots.md`](docs/bots.md).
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
