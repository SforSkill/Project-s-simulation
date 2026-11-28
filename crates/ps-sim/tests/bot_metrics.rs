//! Bot evaluation bench: reproducible scenarios (fixed seeds) measuring how
//! human-like and how sensible the bots are. Uses only the public API, so the
//! same file runs against older bot versions for before/after comparisons.
//!
//! `cargo test -p ps-sim --release --test bot_metrics -- --ignored --nocapture`
//! prints one `METRIC <scenario> <key> <value>` line per measure
//! (protocol: Project-s-lab `docs/bots.md`).

use ps_physics::map::{BrushDef, MapDef, SpawnDef, ZoneDef};
use ps_sim::{Controller, GameData, GameEvent, Level, Sim, SimConfig, SmokeConfig, SmokeVolume};
use ps_sim_core::cmd::{Buttons, UserCmd};
use ps_sim_core::math::forward_to_angles;
use ps_sim_core::{PlayerId, Team, Vec3, ViewAngles};
use ps_weapons::HitGroup;
use std::sync::Arc;

const SEEDS: u64 = 24;

fn data() -> Arc<GameData> {
    let dir = ps_sim_core::config::find_data_dir();
    Arc::new(GameData::load(&dir).expect("game data"))
}

fn bx(min: (f32, f32, f32), max: (f32, f32, f32), mat: &str) -> BrushDef {
    BrushDef::Box {
        min: Vec3::new(min.0, min.1, min.2),
        max: Vec3::new(max.0, max.1, max.2),
        mat: mat.into(),
        players: true,
        bullets: true,
    }
}

/// Open arena with a thick metal wall at z = -516..-500, x = 1300..1700.
fn arena() -> MapDef {
    MapDef {
        name: "bot_arena".into(),
        display_name: "Bot arena".into(),
        version: 1,
        modes: vec!["training".into()],
        brushes: vec![
            bx((-3000.0, -32.0, -3000.0), (3000.0, 0.0, 3000.0), "concrete"),
            bx(
                (1300.0, 0.0, -516.0),
                (1700.0, 200.0, -500.0),
                "metal_thick",
            ),
        ],
        spawns: vec![
            SpawnDef {
                team: Team::Attack,
                pos: Vec3::new(0.0, 1.0, 0.0),
                yaw: 0.0,
            },
            SpawnDef {
                team: Team::Defense,
                pos: Vec3::new(0.0, 1.0, -1000.0),
                yaw: 180.0,
            },
        ],
        dm_spawns: vec![],
        bomb_sites: vec![ZoneDef {
            name: "A".into(),
            team: Team::Spectator,
            min: Vec3::new(-1000.0, 0.0, -1800.0),
            max: Vec3::new(-600.0, 128.0, -1400.0),
        }],
        buy_zones: vec![],
        targets: vec![],
        labels: vec![],
        bounds_min: Vec3::new(-3000.0, -64.0, -3000.0),
        bounds_max: Vec3::new(3000.0, 512.0, 3000.0),
        sky_color: [0.5, 0.6, 0.7],
    }
}

struct Duel {
    sim: Sim,
    bot: PlayerId,
    enemy: PlayerId,
}

/// A bot (Attack) at the origin and a passive human enemy (Defense), far away
/// and out of sight until the scenario places it.
fn duel(seed: u64) -> Duel {
    let d = data();
    let level = Arc::new(Level::build(arena(), &d.materials, &d.movement).unwrap());
    let rules = d.rules_profile("training").unwrap();
    let mut sim = Sim::new(d, level, rules, SimConfig::default(), seed).unwrap();
    let bot = sim
        .add_player("Bot", Controller::Bot, Some(Team::Attack))
        .unwrap();
    let enemy = sim
        .add_player("Enemy", Controller::Human, Some(Team::Defense))
        .unwrap();
    place(&mut sim, bot, Vec3::new(0.0, 1.0, 0.0));
    // Behind the wall (seen from the origin), out of hearing range.
    place(&mut sim, enemy, Vec3::new(1550.0, 1.0, -560.0));
    {
        let p = sim.player_mut(bot).unwrap();
        p.view = ViewAngles::new(0.0, 0.0);
    }
    // Past the spawn weapon deploy, so the first shot measures the reaction.
    steps(&mut sim, 256, None);
    place(&mut sim, bot, Vec3::new(0.0, 1.0, 0.0));
    sim.bots.get_mut(&bot).unwrap().reset_life();
    Duel { sim, bot, enemy }
}

fn place(sim: &mut Sim, id: PlayerId, pos: Vec3) {
    let p = sim.player_mut(id).unwrap();
    p.mv.origin = pos;
    p.mv.velocity = Vec3::ZERO;
}

fn yaw_toward(sim: &Sim, from: PlayerId, to: Vec3) -> ViewAngles {
    let eye = sim.player(from).unwrap().mv.eye(&sim.data.movement);
    let mut a = forward_to_angles((to + Vec3::Y * 50.0 - eye).normalize());
    a.pitch = 0.0;
    a
}

/// Steps `n` ticks; `drive` gives the enemy's held keys for a tick index.
fn steps(sim: &mut Sim, n: u32, drive: Option<(PlayerId, &dyn Fn(u32) -> u32)>) -> Vec<GameEvent> {
    let mut out = Vec::new();
    let mut cmds: Vec<Option<UserCmd>> = (0..64).map(|_| None).collect();
    for i in 0..n {
        if let Some((id, f)) = drive {
            let view = sim.player(id).unwrap().view;
            cmds[id.0 as usize] = Some(UserCmd {
                tick: sim.tick,
                buttons_start: Buttons(f(i)),
                view_start: view,
                view_end: view,
                ..Default::default()
            });
        }
        sim.step(&mut cmds);
        out.extend(sim.drain().0);
    }
    out
}

#[derive(Default)]
struct Acc {
    trials: u32,
    reacted: u32,
    react_sum: f64,
    react: Vec<f64>,
    /// Reaction drawn by the bot itself (perception → decision), seconds.
    sampled: Vec<f64>,
    shots: u32,
    hits: u32,
    heads: u32,
    extra: Vec<(String, f64)>,
}

impl Acc {
    fn take(&mut self, ev: &[GameEvent], bot: PlayerId) {
        self.trials += 1;
        for e in ev {
            match e {
                GameEvent::Shot { shooter, .. } if *shooter == bot => self.shots += 1,
                GameEvent::Damage {
                    attacker, group, ..
                } if *attacker == Some(bot) => {
                    self.hits += 1;
                    if *group == Some(HitGroup::Head) {
                        self.heads += 1;
                    }
                }
                _ => {}
            }
        }
    }

    fn print(&self, name: &str) {
        let n = self.trials.max(1) as f64;
        println!("METRIC {name} trials {}", self.trials);
        println!("METRIC {name} reacted_ratio {:.3}", self.reacted as f64 / n);
        if self.reacted > 0 {
            let mut r = self.react.clone();
            r.sort_by(f64::total_cmp);
            println!(
                "METRIC {name} reaction_ms_mean {:.0}",
                1000.0 * self.react_sum / self.reacted as f64
            );
            println!(
                "METRIC {name} reaction_ms_p10 {:.0}",
                1000.0 * r[r.len() / 10]
            );
            println!(
                "METRIC {name} reaction_ms_p90 {:.0}",
                1000.0 * r[(r.len() * 9 / 10).min(r.len() - 1)]
            );
        }
        if !self.sampled.is_empty() {
            println!(
                "METRIC {name} sampled_reaction_ms_mean {:.0}",
                1000.0 * self.sampled.iter().sum::<f64>() / self.sampled.len() as f64
            );
        }
        println!("METRIC {name} shots_per_trial {:.1}", self.shots as f64 / n);
        if self.shots > 0 {
            println!(
                "METRIC {name} accuracy {:.3}",
                self.hits as f64 / self.shots as f64
            );
        }
        if self.hits > 0 {
            println!(
                "METRIC {name} headshot_ratio {:.3}",
                self.heads as f64 / self.hits as f64
            );
        }
        for (k, v) in &self.extra {
            println!("METRIC {name} {k} {v:.3}");
        }
    }
}

/// Runs `ticks` after the enemy appears and records reaction (first shot).
fn engagement(
    d: &mut Duel,
    acc: &mut Acc,
    ticks: u32,
    drive: Option<&dyn Fn(u32) -> u32>,
) -> Vec<GameEvent> {
    let dt = d.sim.dt();
    let mut cmds: Vec<Option<UserCmd>> = (0..64).map(|_| None).collect();
    let mut all = Vec::new();
    let mut first = None;
    let mut sampled = None;
    for i in 0..ticks {
        if let Some(f) = drive {
            let view = d.sim.player(d.enemy).unwrap().view;
            cmds[d.enemy.0 as usize] = Some(UserCmd {
                tick: d.sim.tick,
                buttons_start: Buttons(f(i)),
                view_start: view,
                view_end: view,
                ..Default::default()
            });
        }
        d.sim.step(&mut cmds);
        if sampled.is_none() {
            sampled = d
                .sim
                .bot_debug(d.bot)
                .and_then(|b| b.reaction_ms)
                .map(|r| r as f64 / 1000.0);
        }
        let ev = d.sim.drain().0;
        if first.is_none()
            && ev
                .iter()
                .any(|e| matches!(e, GameEvent::Shot { shooter, .. } if *shooter == d.bot))
        {
            first = Some(i as f64 * dt);
        }
        all.extend(ev);
    }
    acc.take(&all, d.bot);
    if let Some(t) = first {
        acc.reacted += 1;
        acc.react_sum += t;
        acc.react.push(t);
    }
    acc.sampled.extend(sampled);
    all
}

fn tough(sim: &mut Sim, id: PlayerId) {
    let p = sim.player_mut(id).unwrap();
    p.health = 100_000;
}

/// 1. Bot holding the angle, enemy appears in front at `dist`.
fn frontal(dist: f32, seeds: u64) -> Acc {
    let mut acc = Acc::default();
    for s in 0..seeds {
        let mut d = duel(s);
        let pos = Vec3::new(0.0, 1.0, -dist);
        let v = yaw_toward(&d.sim, d.bot, pos);
        d.sim.player_mut(d.bot).unwrap().view = v;
        tough(&mut d.sim, d.enemy);
        place(&mut d.sim, d.enemy, pos);
        engagement(&mut d, &mut acc, 384, None);
    }
    acc
}

/// 2. Enemy appears off the crosshair (55°, peripheral vision).
fn unexpected(seeds: u64) -> Acc {
    let mut acc = Acc::default();
    for s in 0..seeds {
        let mut d = duel(s);
        let pos = Vec3::new(0.0, 1.0, -900.0);
        let mut v = yaw_toward(&d.sim, d.bot, pos);
        v.yaw += 55.0;
        d.sim.player_mut(d.bot).unwrap().view = v;
        tough(&mut d.sim, d.enemy);
        place(&mut d.sim, d.enemy, pos);
        engagement(&mut d, &mut acc, 384, None);
    }
    acc
}

fn angle_to(sim: &Sim, from: PlayerId, to: PlayerId) -> f32 {
    let me = sim.player(from).unwrap();
    let eye = me.mv.eye(&sim.data.movement);
    let tgt = sim.player(to).unwrap().mv.origin + Vec3::Y * 50.0;
    let dir = (tgt - eye).normalize();
    me.view
        .forward()
        .dot(dir)
        .clamp(-1.0, 1.0)
        .acos()
        .to_degrees()
}

/// 3. Enemy seen, then hidden behind the wall and moving: does the bot keep
///    tracking the true (hidden) position?
fn behind_wall(seeds: u64) -> Acc {
    let mut acc = Acc::default();
    let mut err_sum = 0.0;
    let mut err_n = 0.0;
    let mut close = 0.0;
    for s in 0..seeds {
        let mut d = duel(s);
        place(&mut d.sim, d.bot, Vec3::new(1500.0, 1.0, 400.0));
        let start = Vec3::new(1200.0, 1.0, -800.0);
        let v = yaw_toward(&d.sim, d.bot, start);
        d.sim.player_mut(d.bot).unwrap().view = v;
        place(&mut d.sim, d.enemy, start);
        tough(&mut d.sim, d.enemy);
        steps(&mut d.sim, 96, None);
        // Hidden behind the wall, then walks sideways while hidden.
        place(&mut d.sim, d.enemy, Vec3::new(1500.0, 1.0, -800.0));
        engagement(&mut d, &mut acc, 1, None);
        for i in 0..384u32 {
            let x = 1400.0 + 200.0 * ((i as f32) / 384.0);
            place(&mut d.sim, d.enemy, Vec3::new(x, 1.0, -800.0 - i as f32));
            steps(&mut d.sim, 1, None);
            if i > 128 {
                let e = angle_to(&d.sim, d.bot, d.enemy);
                err_sum += e as f64;
                err_n += 1.0;
                if e < 2.0 {
                    close += 1.0;
                }
            }
        }
    }
    acc.extra
        .push(("hidden_aim_error_deg_mean".into(), err_sum / err_n));
    acc.extra
        .push(("hidden_on_target_ratio".into(), close / err_n));
    acc
}

/// 4. Enemy strafing left/right, changing direction every `period` ticks.
fn strafing(period: u32, seeds: u64) -> Acc {
    let mut acc = Acc::default();
    for s in 0..seeds {
        let mut d = duel(s);
        let pos = Vec3::new(0.0, 1.0, -800.0);
        let v = yaw_toward(&d.sim, d.bot, pos);
        d.sim.player_mut(d.bot).unwrap().view = v;
        tough(&mut d.sim, d.enemy);
        place(&mut d.sim, d.enemy, pos);
        let drive = move |i: u32| {
            if (i / period).is_multiple_of(2) {
                Buttons::LEFT
            } else {
                Buttons::RIGHT
            }
        };
        engagement(&mut d, &mut acc, 512, Some(&drive));
    }
    acc
}

/// 5. Bot fully flashed when the enemy appears.
fn flashed(seeds: u64) -> Acc {
    let mut acc = Acc::default();
    for s in 0..seeds {
        let mut d = duel(s);
        let pos = Vec3::new(0.0, 1.0, -800.0);
        let v = yaw_toward(&d.sim, d.bot, pos);
        let now = d.sim.now();
        let p = d.sim.player_mut(d.bot).unwrap();
        p.view = v;
        p.flash = (now, 2.0, 1.0);
        tough(&mut d.sim, d.enemy);
        place(&mut d.sim, d.enemy, pos);
        engagement(&mut d, &mut acc, 512, None);
    }
    acc
}

/// 6. Enemy behind an opaque smoke.
fn smoked(seeds: u64) -> Acc {
    let mut acc = Acc::default();
    let cfg = SmokeConfig::default();
    for s in 0..seeds {
        let mut d = duel(s);
        let pos = Vec3::new(0.0, 1.0, -900.0);
        let now = d.sim.now();
        let smoke = SmokeVolume::fill(
            1,
            Vec3::new(0.0, 8.0, -450.0),
            &d.sim.level.world,
            &cfg,
            now,
        );
        d.sim.smokes.push(smoke);
        steps(&mut d.sim, 400, None);
        place(&mut d.sim, d.bot, Vec3::new(0.0, 1.0, 0.0));
        d.sim.bots.get_mut(&d.bot).unwrap().reset_life();
        let v = yaw_toward(&d.sim, d.bot, pos);
        d.sim.player_mut(d.bot).unwrap().view = v;
        tough(&mut d.sim, d.enemy);
        place(&mut d.sim, d.enemy, pos);
        engagement(&mut d, &mut acc, 384, None);
    }
    acc
}

/// 7. Kill duel: normal health, measures time to kill.
fn kill_duel(dist: f32, seeds: u64) -> Acc {
    let mut acc = Acc::default();
    let mut kills = 0.0;
    for s in 0..seeds {
        let mut d = duel(s);
        let pos = Vec3::new(0.0, 1.0, -dist);
        let v = yaw_toward(&d.sim, d.bot, pos);
        d.sim.player_mut(d.bot).unwrap().view = v;
        place(&mut d.sim, d.enemy, pos);
        let ev = engagement(&mut d, &mut acc, 640, None);
        if ev
            .iter()
            .any(|e| matches!(e, GameEvent::Kill { killer, .. } if *killer == Some(d.bot)))
        {
            kills += 1.0;
        }
    }
    acc.extra.push(("kill_ratio".into(), kills / seeds as f64));
    acc
}

/// 15. Full 5v5 competitive match, 10 bots.
fn full_match(seed: u64, seconds: f32) {
    let d = data();
    let level =
        Arc::new(Level::build(d.maps["ps_citadel"].clone(), &d.materials, &d.movement).unwrap());
    let mut rules = d.rules_profile("competitive").unwrap();
    rules.warmup_time = 0.0;
    let mut sim = Sim::new(d, level, rules, SimConfig::default(), seed).unwrap();
    for i in 0..10 {
        sim.add_player(&format!("Bot {i}"), Controller::Bot, None)
            .unwrap();
    }
    sim.force_start();
    let mut cmds: Vec<Option<UserCmd>> = (0..64).map(|_| None).collect();
    let ticks = (seconds * 128.0) as u32;
    let mut worst = 0.0f64;
    let (mut worst_nade, mut worst_other) = (0.0f64, 0.0f64);
    let mut times = Vec::with_capacity(ticks as usize);
    let mut ev = Vec::new();
    let mut stuck_samples = [0u32; 3];
    let mut alive_samples = [0u32; 3];
    let trace = std::env::var_os("BOT_TRACE").is_some();
    let mut intents: std::collections::BTreeMap<&'static str, u32> = Default::default();
    let mut last: Vec<Option<Vec3>> = vec![None; 10];
    for t in 0..ticks {
        let c = std::time::Instant::now();
        sim.step(&mut cmds);
        let el = c.elapsed().as_secs_f64() * 1e6;
        worst = worst.max(el);
        times.push(el);
        let new = sim.drain().0;
        // Smoke flood fill at detonation is an engine cost (same for humans).
        if new.iter().any(|e| {
            matches!(
                e,
                GameEvent::GrenadeDetonated { .. } | GameEvent::SmokeSpawned { .. }
            )
        }) {
            worst_nade = worst_nade.max(el);
        } else {
            worst_other = worst_other.max(el);
        }
        ev.extend(new);
        // Navigation blockage: alive, round live, moved < 8 units in 2 s.
        if t % 256 == 0 {
            for (i, p) in sim.iter_players().enumerate().take(10) {
                if p.alive && !sim.rules.players_frozen() {
                    let team = p.team as usize;
                    alive_samples[team] += 1;
                    if let Some(l) = last[i]
                        && l.distance(p.mv.origin) < 8.0
                    {
                        stuck_samples[team] += 1;
                    }
                    if let Some(dbg) = sim.bot_debug(p.id) {
                        *intents.entry(dbg.intent).or_default() += 1;
                        if trace && t % 1280 == 0 {
                            eprintln!(
                                "TRACE t={:.0} {:?} {} active={:?} prim={:?} sec={:?} reload={:?} deploy={:.1} pos={:.0?} {:?}",
                                sim.now(),
                                p.team,
                                p.id.0,
                                p.active,
                                p.inv.primary.as_ref().map(|g| (g.1.mag, g.1.reserve)),
                                p.inv.secondary.as_ref().map(|g| (g.1.mag, g.1.reserve)),
                                p.hand.reload_until,
                                p.hand.deploy_until,
                                p.mv.origin,
                                dbg
                            );
                        }
                    }
                    last[i] = Some(p.mv.origin);
                } else {
                    last[i] = None;
                }
            }
        }
    }
    times.sort_by(f64::total_cmp);
    let n = |f: &dyn Fn(&GameEvent) -> bool| ev.iter().filter(|e| f(e)).count();
    let rounds = n(&|e| matches!(e, GameEvent::RoundEnded { .. }));
    let kills = n(&|e| matches!(e, GameEvent::Kill { .. }));
    let hs = n(&|e| matches!(e, GameEvent::Kill { headshot: true, .. }));
    let plants = n(&|e| matches!(e, GameEvent::BombPlanted { .. }));
    let defuses = n(&|e| matches!(e, GameEvent::BombDefused { .. }));
    let nades = n(&|e| matches!(e, GameEvent::GrenadeThrown { .. }));
    let (mut shots, mut hits) = (0u32, 0u32);
    for p in sim.iter_players() {
        shots += p.stats.shots;
        hits += p.stats.hits;
    }
    let name = format!("match_s{seed}");
    println!("METRIC {name} rounds {rounds}");
    println!("METRIC {name} kills {kills}");
    println!(
        "METRIC {name} kill_headshot_ratio {:.3}",
        hs as f64 / kills.max(1) as f64
    );
    println!(
        "METRIC {name} accuracy {:.3}",
        hits as f64 / shots.max(1) as f64
    );
    println!("METRIC {name} plants {plants}");
    println!("METRIC {name} defuses {defuses}");
    println!("METRIC {name} grenades {nades}");
    println!(
        "METRIC {name} stationary_ratio {:.3}",
        stuck_samples.iter().sum::<u32>() as f64 / alive_samples.iter().sum::<u32>().max(1) as f64
    );
    println!(
        "METRIC {name} stationary_attack {:.3}",
        stuck_samples[1] as f64 / alive_samples[1].max(1) as f64
    );
    for (k, v) in &intents {
        println!("METRIC {name} intent_{k} {v}");
    }
    for e in &ev {
        if let GameEvent::RoundEnded { winner, reason, .. } = e {
            println!("METRIC {name} round_end {winner:?}:{reason:?}");
        }
    }
    println!("METRIC {name} score {:?}", sim.rules.scores);
    println!(
        "METRIC {name} step_us_mean {:.1}",
        times.iter().sum::<f64>() / times.len() as f64
    );
    println!(
        "METRIC {name} step_us_p99 {:.1}",
        times[times.len() * 99 / 100]
    );
    println!("METRIC {name} step_us_max {worst:.1}");
    println!("METRIC {name} step_us_max_grenade_ticks {worst_nade:.1}");
    println!("METRIC {name} step_us_max_other_ticks {worst_other:.1}");
    println!(
        "METRIC {name} tick_budget_used_p99 {:.4}",
        times[times.len() * 99 / 100] / 7812.5
    );
}

#[test]
#[ignore = "bench: prints bot metrics"]
fn bot_metrics() {
    frontal(600.0, SEEDS).print("frontal_600");
    frontal(1800.0, SEEDS).print("frontal_1800");
    unexpected(SEEDS).print("unexpected_55deg");
    behind_wall(SEEDS).print("behind_wall");
    strafing(40, SEEDS).print("strafing_0.31s");
    flashed(SEEDS).print("flashed_2s");
    smoked(SEEDS).print("smoke");
    kill_duel(800.0, SEEDS).print("kill_duel_800");
    for seed in [3, 5] {
        full_match(seed, 300.0);
    }
}

// ---------------------------------------------------------------- guards
// Fast checks run by `cargo test`: the bots must stay human-like and must
// not use information a player would not have.

fn extra(acc: &Acc, key: &str) -> f64 {
    acc.extra
        .iter()
        .find(|(k, _)| k == key)
        .map_or(f64::NAN, |e| e.1)
}

#[test]
fn bots_do_not_track_enemies_through_walls() {
    let acc = behind_wall(4);
    assert!(extra(&acc, "hidden_on_target_ratio") < 0.05);
    assert_eq!(acc.shots, 0, "no shot at a hidden enemy");
}

#[test]
fn reaction_is_never_instant_and_varies() {
    let acc = frontal(600.0, 6);
    assert_eq!(acc.reacted, 6);
    let min = acc.react.iter().copied().fold(f64::MAX, f64::min);
    let max = acc.react.iter().copied().fold(0.0, f64::max);
    assert!(min > 0.15, "first shot after {min} s");
    assert!(max - min > 0.01, "reaction must vary between encounters");
    for r in &acc.sampled {
        assert!((0.12..0.9).contains(r), "sampled reaction {r} s");
    }
}

#[test]
fn flashed_bot_holds_fire_while_blind() {
    let acc = flashed(4);
    for t in &acc.react {
        assert!(*t > 1.4, "shot {t} s after a full 2 s flash");
    }
}

#[test]
fn smoke_blocks_the_engagement() {
    let acc = smoked(4);
    // The enemy stands still behind the smoke: no reason to see it.
    for t in &acc.react {
        assert!(*t > 0.5, "shot through the smoke after {t} s");
    }
}
