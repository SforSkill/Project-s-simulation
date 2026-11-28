# Bots

Code : `crates/ps-sim/src/bots/` (`BotBrain`, `bot_buy`), navigation : `NavGraph` dans `crates/ps-sim/src/level.rs`. Banc de mesure : `crates/ps-sim/tests/bot_metrics.rs`.

Objectif : **visée humaine et imparfaite, bon sens du jeu.** Les bots tournent sur le serveur et produisent des `UserCmd` ordinaires (changements de touches encodés en événements dans le tick, comme un client) : mêmes armes, même recul, mêmes règles que les humains, aucun multiplicateur ni aide à la visée. Ils sont déterministes pour une graine donnée (`DetRng`, ordre des bots fixe).

## Configuration (`server.toml`)

| Clé | Défaut | Sens |
|---|---|---|
| `bots` | 0 | bots ajoutés au démarrage |
| `bot_difficulty` | 0.5 | ancien réglage unique, utilisé seulement sans table `[bot]` (`BotTuning::from_difficulty`) |
| `fill_with_bots` | `false` | complète les deux équipes jusqu'à `team_size` |

Table `[bot]` (au singulier : `bots` est déjà le nombre de bots ; `BotTuning`, chaque valeur dans `[0, 1]`, `validate()` refuse le reste) :

| Clé | Défaut | Règle |
|---|---|---|
| `mechanical_skill` | 0.35 | réaction, vitesse et précision de visée, contrôle du recul, suivi, counter-strafe |
| `tactical_intelligence` | 0.80 | placement, choix des duels, risques, usage de l'information, objectif, économie, grenades |
| `teamwork` | 0.75 | trades, soutien, partage d'information, attente des coéquipiers |
| `aggressiveness` | 0.50 | propension à prendre les duels et à pousser |
| `reaction_variability` | 0.20 | dispersion du temps de réaction |
| `human_error` | 0.25 | erreurs occasionnelles : viseur mal placé, counter-strafe tardif, tir impatient |
| `personality_spread` | 0.10 | écart d'un bot à l'autre (0 = bots identiques) |

préréglages (`BotTuning::preset`, `--bot-preset` côté serveur) : `easy`, `normal`, `hard`, `expert`, `smart` (bon jeu, mauvaise visée), `aimer` (l'inverse). `Sim::set_bot_tuning` change les réglages en cours de partie.

Temps de réaction tiré à chaque nouveau contact, selon `mechanical_skill` : facile (0) 450–750 ms, normal (0.4) 280–450 ms, difficile (0.7) 200–320 ms, expert (1) 150–250 ms, plus le temps de perception (exposition) et d'acquisition de la visée.

Rôles attribués dans l'ordre d'arrivée dans l'équipe : Entry, Support, Rifler, Anchor, Sniper, Lurker (`Role`, `RoleTraits`).

## Architecture

IA à utilité avec hystérésis, plus une machine à états d'intentions (`Intent` : Objective, Engage, Hunt, Hold, Cover, Reload, Support, Regroup, Save, Plant, Defuse, Utility). Aucun LLM, réseau ou GPU.

| Couche | Fichier | Fréquence (sim 128 Hz) |
|---|---|---|
| Visée (vitesse et accélération bornées, dépassement, erreur qui se résorbe, tremblement, suivi en retard) | `aim.rs` | chaque tick |
| Perception : vision (champ de vue, traces, fumées, flash), ouïe (pas, tirs, rechargement, explosions), mémoire qui s'estompe | `perception.rs` | 32 Hz |
| Décision tactique | `mod.rs` (`decide`) | 8 Hz |
| Replanification de chemin | `mod.rs` (`follow`) | 16 Hz, 2 recherches A* par tick pour tous les bots |
| Équipe : annonces retardées et imprécises, combats en cours, morts, plan de manche | `team.rs` (`TeamBoard`) | 1 Hz |

Les fréquences sont décalées par bot. Un événement critique (dégât reçu, flash, nouveau contact, fin du temps de réaction) déclenche une décision immédiate.

**Perception séparée de la vérité du monde** : un bot n'agit que sur sa mémoire (`Memory`), alimentée par ce qu'il voit et entend. Un ennemi caché derrière un mur ou une fumée n'est pas suivi ; une position annoncée par un coéquipier arrive en retard et avec une erreur.

## Comportement

- **Tir** : coup par coup à longue distance, rafales à mi-distance, spray de près ; abandon d'un spray qui part trop haut ; pas de tir avant d'être arrêté (counter-strafe dont la qualité dépend de `mechanical_skill`). Visée au torse le plus souvent ; la tête surtout de près et pour les bots habiles.
- **Placement** : viseur posé sur les angles par la géométrie (11 rayons), positions de défense près des murs, couverture pour recharger, changement d'angle après un duel qui s'éternise.
- **Navigation** : `NavGraph` existant ; A* avec coût de danger (contacts connus, zones de morts récentes), budget d'expansions, composantes connexes pour rejeter vite un chemin impossible. Déblocage sans téléportation.
- **Compétitif** : les attaquants choisissent un site, attendent aux points d'appui puis exécutent ; bombe posée, ils jouent la bombe. Les défenseurs tiennent leurs sites et tournent sur appel de pression. Grenades lancées avec une erreur de lancer.
- **Achats** (économie active) : économie d'équipe (eco commun quand l'équipe ne peut pas acheter), arme selon le rôle, puis armure, kit (défense) et grenades.
- **Mort ou flash** : un bot aveuglé ne tire pas tant qu'il ne voit pas ; un mort laisse une zone dangereuse aux coéquipiers.

Diagnostic : `Sim::bot_debug(id)` renvoie un `BotDebug` (intention, raisons, destination, cible) ; réservé aux outils de développement, rien n'est envoyé aux clients par défaut.

## Mesures

`cargo test -p ps-sim --release --test bot_metrics -- --ignored --nocapture` imprime des lignes `METRIC` (24 graines par scénario) : duels de face à 600 et 1800, ennemi inattendu à 55°, ennemi caché derrière un mur, cible qui strafe, bot flashé, fumée, duel à mort, et deux matchs compétitifs 5v5. `BOT_TRACE=1` ajoute l'état des bots toutes les 10 s.

Tests de garde (lancés par `cargo test`) : pas de suivi à travers les murs, réaction jamais instantanée et variable, pas de tir aveuglé, fumée opaque, déterminisme d'un match compétitif.
