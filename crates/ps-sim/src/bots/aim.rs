//! Human-like view control: bounded angular speed and acceleration, early
//! deceleration, overshoot/undershoot, crosshair error that settles, tremor
//! and lagging target tracking. Produces ordinary view angles.

use super::tuning::Skill;
use glam::Vec3;
use ps_sim_core::DetMath;
use ps_sim_core::math::{forward_to_angles, wrap_degrees};
use ps_sim_core::{DetRng, PlayerId, ViewAngles};

#[derive(Debug, Clone, Default)]
pub struct Aim {
    /// Angular velocity (pitch, yaw), deg/s.
    vel: (f32, f32),
    /// Speed gain of the current flick (> 1 overshoots, < 1 undershoots).
    gain: f32,
    /// Crosshair error at acquisition (pitch, yaw), deg, and when it started.
    offset: (f32, f32),
    offset_at: f64,
    /// Hand tremor random walk (pitch, yaw), deg.
    tremor: (f32, f32),
    /// Engagement state.
    pub target: Option<PlayerId>,
    pub aim_head: bool,
    /// Tracked point and its lagging velocity estimate.
    obs_point: Vec3,
    obs_time: f64,
    track_vel: Vec3,
    last_goal: Option<ViewAngles>,
}

impl Aim {
    /// New engagement on `id`: draws the initial crosshair error and the
    /// intent (head or body) once. `travel` is the angle (deg) between the
    /// crosshair and the target: a long flick lands less precisely (Fitts).
    pub fn engage(
        &mut self,
        id: PlayerId,
        skill: &Skill,
        rng: &mut DetRng,
        now: f64,
        dist: f32,
        travel: f32,
    ) {
        if self.target == Some(id) {
            return;
        }
        self.target = Some(id);
        // Heads mostly at close/mid range and for skilled bots.
        let range_f = (1.0 - dist / 3000.0).clamp(0.3, 1.0);
        self.aim_head = rng.chance(skill.head_bias * range_f);
        let flick = (0.25 + travel / 30.0).min(1.6);
        let mut mag = skill.acquire_err * flick * rng.range_f32(0.4, 1.2);
        if rng.chance(skill.err * 0.3) {
            // Misread: crosshair noticeably off at the start.
            mag *= 2.0;
        }
        let a = rng.range_f32(0.0, std::f32::consts::TAU);
        self.offset = (a.det_sin() * mag * 0.6, a.det_cos() * mag);
        self.offset_at = now;
        self.track_vel = Vec3::ZERO;
        self.obs_time = now;
        self.new_flick(skill, rng);
    }

    pub fn disengage(&mut self) {
        self.target = None;
    }

    fn new_flick(&mut self, skill: &Skill, rng: &mut DetRng) {
        let spread = 0.08 + 0.22 * (1.0 - skill.mech) + 0.1 * skill.err;
        self.gain = (1.0 + rng.range_f32(-spread, spread * 1.2)).clamp(0.7, 1.45);
    }

    /// Feeds a perceived target point (at perception rate).
    pub fn observe(&mut self, point: Vec3, vel: Vec3, now: f64, skill: &Skill) {
        let dt = (now - self.obs_time).clamp(0.0, 0.25) as f32;
        let k = (dt / skill.track_lag.max(0.02)).min(1.0);
        self.track_vel = self.track_vel.lerp(vel, k);
        self.obs_point = point;
        self.obs_time = now;
    }

    /// Where the bot thinks the target is now (lagging velocity extrapolation).
    pub fn predicted(&self, now: f64) -> Vec3 {
        let dt = ((now - self.obs_time) as f32).min(0.2);
        self.obs_point + self.track_vel * dt
    }

    /// Remaining crosshair error from the acquisition (deg).
    pub fn offset_now(&self, now: f64, skill: &Skill) -> (f32, f32) {
        let t = (now - self.offset_at) as f32;
        let k = (-t / skill.settle.max(0.02)).det_exp();
        // Small residual error that never fully disappears.
        let floor = 0.15 + 0.5 * (1.0 - skill.mech);
        let fy = self.offset.1 * k;
        let fp = self.offset.0 * k;
        (
            fp + fp.signum() * floor * 0.3 * (1.0 - k),
            fy + fy.signum() * floor * 0.3 * (1.0 - k),
        )
    }

    /// One tick of view control toward `goal`. `combat` adds tremor and uses
    /// the full speed; otherwise the bot turns calmly.
    pub fn step(
        &mut self,
        from: ViewAngles,
        goal: ViewAngles,
        dt: f32,
        skill: &Skill,
        rng: &mut DetRng,
        combat: bool,
    ) -> ViewAngles {
        if let Some(last) = self.last_goal {
            let jump = wrap_degrees(goal.yaw - last.yaw).abs() + (goal.pitch - last.pitch).abs();
            if jump > 12.0 {
                self.new_flick(skill, rng);
            }
        }
        self.last_goal = Some(goal);
        let (vmax, acc) = if combat {
            (skill.max_turn, skill.accel)
        } else {
            (skill.max_turn * 0.45, skill.accel * 0.5)
        };
        let gain = if combat { self.gain } else { 1.0 };
        let axis = |err: f32, v: &mut f32| {
            // Time-optimal approach with a braking distance, scaled by the gain.
            let want = err.signum() * (2.0 * acc * err.abs()).sqrt().min(vmax) * gain;
            let dv = (want - *v).clamp(-acc * dt, acc * dt);
            *v += dv;
            *v * dt
        };
        let ey = wrap_degrees(goal.yaw - from.yaw);
        let ep = goal.pitch - from.pitch;
        let (mut vp, mut vy) = self.vel;
        let sp = axis(ep, &mut vp);
        let sy = axis(ey, &mut vy);
        self.vel = (vp, vy);
        let mut out = ViewAngles::new(from.pitch + sp, from.yaw + sy);
        if combat {
            let amp = skill.tremor;
            let w = |t: &mut f32, rng: &mut DetRng| {
                *t += rng.range_f32(-1.0, 1.0) * amp * dt * 10.0;
                *t *= (1.0 - dt * 4.0).max(0.0);
            };
            let (mut tp, mut ty) = self.tremor;
            w(&mut tp, rng);
            w(&mut ty, rng);
            self.tremor = (tp, ty);
            out = ViewAngles::new(out.pitch + tp * dt * 8.0, out.yaw + ty * dt * 8.0);
        }
        out
    }
}

/// Angles from `eye` to `point`.
pub fn angles_to(eye: Vec3, point: Vec3) -> ViewAngles {
    forward_to_angles((point - eye).normalize_or_zero())
}

/// Angular distance between two view directions (deg).
pub fn angle_between(a: ViewAngles, b: ViewAngles) -> f32 {
    wrap_degrees(a.yaw - b.yaw)
        .abs()
        .det_hypot((a.pitch - b.pitch).abs())
}
