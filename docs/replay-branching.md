# Replays contrefactuels (`ps_sim_net::branch`)

« Et si ce joueur n'avait pas pris ce peek ? » : rejouer un match jusqu'à un tick, changer des commandes, laisser la simulation continuer, puis comparer avec ce qui s'est vraiment passé.

## Principe

Aucun second moteur, aucun second format :
- les trames sont celles de `record` (`.psrp`) ;
- une branche est le même `Sim`, cloné au tick de départ et avancé avec les commandes enregistrées, sauf là où l'appelant les modifie ;
- les bots redécident dans la branche, puisqu'ils font partie de la simulation.

## API

- `Timeline::load(data, bytes, keyframe_every)` simule le replay une fois et garde :
  - une image complète de la simulation tous les `keyframe_every` ticks ;
  - le hash d'état après chaque tick.
  Il échoue comme `record::play` si les données de jeu diffèrent de l'enregistrement.
- `at(tick)` remonte à l'image la plus proche puis rejoue. L'état obtenu est identique, au hash près, à celui de l'enregistrement.
- `branch(from, until, edit)` renvoie :
  - les événements enregistrés et ceux de la branche sur `from..until` ;
  - `diverged_at` : le premier tick où l'état diffère ;
  - le curseur final, pour continuer.
  Les entrées enregistrées qui n'ont plus de sens dans la branche (achat d'un joueur désormais mort) sont comptées dans `refused_inputs`, pas appliquées.
- `override_slot(slot, f)` remplace les commandes d'un joueur.

## Replays non fiables

Un `.psrp` peut venir de l'extérieur (envoi, téléchargement). Garde-fous :
- `MAX_TICKS` (3 h à 128 Hz) est vérifié trame par trame, avant toute allocation proportionnelle à la longueur ;
- au plus `MAX_KEYFRAMES` (512) images : au-delà, elles sont plus espacées que demandé ;
- une branche ne dépasse pas la fin du replay de plus de `MAX_BRANCH_TAIL` (10 min).

## Tests (`crates/ps-sim-net/tests/branch.rs`)

Sur un match compétitif de 30 s (un humain scripté et cinq bots) :
- seeking : tout tick retrouve le hash enregistré ;
- branche sans modification : aucune divergence ;
- branche modifiée : divergence en moins de 2 ticks, déterministe d'une exécution à l'autre ;
- replay de 4 milliards de ticks et branche trop longue : refusés.

## Limites

- Mémoire : une image est un `Sim` complet. Sur un long match, choisir `keyframe_every` en conséquence ; le plafond de 512 images protège l'hôte.
- Reprise par un humain, checkpoints, branches enregistrées, variations et scénarios : voir [replay-retry.md](replay-retry.md).
