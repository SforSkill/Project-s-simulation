//! Collective blackboard of one team of bots: plausible, delayed and imprecise
//! communication (callouts), fights in progress, deaths and the round plan.

use glam::Vec3;
use ps_sim_core::PlayerId;

/// "Enemy there" from a teammate, delivered after a speaking delay.
#[derive(Debug, Clone, Copy)]
pub struct Callout {
    pub enemy: PlayerId,
    pub pos: Vec3,
    pub error: f32,
    pub deliver_at: f64,
    pub from: PlayerId,
}

/// A teammate is fighting at `pos`, facing `threat`.
#[derive(Debug, Clone, Copy)]
pub struct Fight {
    pub ally: PlayerId,
    pub pos: Vec3,
    pub threat: Vec3,
    pub at: f64,
}

#[derive(Debug, Clone, Default)]
pub struct TeamBoard {
    pub callouts: Vec<Callout>,
    pub fights: Vec<Fight>,
    pub deaths: Vec<(Vec3, f64)>,
    /// Attack: chosen bomb site; defense: unused.
    pub plan_site: Option<u8>,
    pub plan_round: u16,
    /// Attack: go time (stop waiting at the staging points).
    pub execute: bool,
    /// Defense: site under pressure (rotation call).
    pub pressure: Option<(u8, f64)>,
}

impl TeamBoard {
    pub fn prune(&mut self, now: f64) {
        self.callouts.retain(|c| now - c.deliver_at < 4.0);
        self.fights.retain(|f| now - f.at < 1.5);
        self.deaths.retain(|d| now - d.1 < 25.0);
    }

    pub fn reset_round(&mut self, round: u16) {
        self.callouts.clear();
        self.fights.clear();
        self.deaths.clear();
        self.plan_site = None;
        self.plan_round = round;
        self.execute = false;
        self.pressure = None;
    }

    /// Delivered callouts not yet consumed by `me`.
    pub fn delivered(&self, me: PlayerId, since: f64, now: f64) -> impl Iterator<Item = &Callout> {
        self.callouts
            .iter()
            .filter(move |c| c.from != me && c.deliver_at > since && c.deliver_at <= now)
    }
}

/// What one bot wants to publish after its think (applied by the simulation
/// in bot id order, so the board stays deterministic).
#[derive(Debug, Clone, Default)]
pub struct Outbox {
    pub callouts: Vec<Callout>,
    pub fight: Option<Fight>,
    pub plan_site: Option<u8>,
    pub execute: bool,
    pub pressure: Option<(u8, f64)>,
}

impl Outbox {
    pub fn apply(&mut self, b: &mut TeamBoard) {
        b.callouts.append(&mut self.callouts);
        if let Some(f) = self.fight.take() {
            b.fights.retain(|x| x.ally != f.ally);
            b.fights.push(f);
        }
        if let Some(s) = self.plan_site.take() {
            b.plan_site = Some(s);
        }
        if std::mem::take(&mut self.execute) {
            b.execute = true;
        }
        if let Some(p) = self.pressure.take() {
            b.pressure = Some(p);
        }
    }
}
