//! AMLL 解析阻尼弹簧物理求解器与纵向滚屏动态策略。
//!
//! 1:1 移植自 `/tmp/amll-ref/packages/core/src/utils/spring.ts` 与 `lyric-player/base/spring.ts`。

/// 阻尼弹簧物理参数。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpringParams {
    pub mass: f64,
    pub damping: f64,
    pub stiffness: f64,
    pub soft: bool,
}

impl Default for SpringParams {
    fn default() -> Self {
        Self {
            mass: 1.0,
            damping: 10.0,
            stiffness: 100.0,
            soft: false,
        }
    }
}

/// SPlayer-Next `settings.ts` overrides the AMLL vertical spring. Its
/// playback policy changes stiffness and damping but preserves this mass.
pub const POS_Y_DEFAULT: SpringParams = SpringParams {
    mass: 1.0,
    damping: 15.0,
    stiffness: 100.0,
    soft: false,
};

/// AMLL 主歌词行缩放默认弹簧参数（`lyric-player/base/index.ts:192-196`）。
pub const SCALE_MAIN_DEFAULT: SpringParams = SpringParams {
    mass: 2.0,
    damping: 25.0,
    stiffness: 100.0,
    soft: false,
};

/// AMLL 背景人声缩放默认弹簧参数（`lyric-player/base/index.ts:197-201`）。
pub const SCALE_BG_DEFAULT: SpringParams = SpringParams {
    mass: 1.0,
    damping: 20.0,
    stiffness: 50.0,
    soft: false,
};

const SLOW_STIFFNESS: f64 = 90.0;
const SLOW_DAMPING: f64 = 15.0;
const MEDIUM_STIFFNESS: f64 = 140.0;
const MEDIUM_DAMPING: f64 = 22.0;
const MIN_INTERVAL_MS: f64 = 100.0;
const MAX_INTERVAL_MS: f64 = 800.0;
const MIN_STIFFNESS: f64 = 170.0;
const MAX_STIFFNESS: f64 = 220.0;
const DAMPING_MULTIPLIER: f64 = 2.2;
const INTERVAL_EXPONENT: f64 = 0.2;

/// AMLL `getPosYSpringPolicy`（`lyric-player/base/spring.ts:27-78`）。
#[must_use]
pub fn pos_y_spring_policy(
    is_seeking: bool,
    is_interlude_active: bool,
    interval_ms: Option<f64>,
    is_end_of_song: bool,
) -> SpringParams {
    if is_seeking || is_interlude_active {
        return SpringParams {
            mass: POS_Y_DEFAULT.mass,
            stiffness: SLOW_STIFFNESS,
            damping: SLOW_DAMPING,
            soft: false,
        };
    }

    if is_end_of_song {
        return SpringParams {
            mass: POS_Y_DEFAULT.mass,
            stiffness: MEDIUM_STIFFNESS,
            damping: MEDIUM_DAMPING,
            soft: false,
        };
    }

    let Some(interval) = interval_ms.filter(|v| v.is_finite()) else {
        return SpringParams {
            mass: POS_Y_DEFAULT.mass,
            stiffness: SLOW_STIFFNESS,
            damping: SLOW_DAMPING,
            soft: false,
        };
    };

    let clamped = interval.clamp(MIN_INTERVAL_MS, MAX_INTERVAL_MS);
    let ratio = (1.0 - (clamped - MIN_INTERVAL_MS) / (MAX_INTERVAL_MS - MIN_INTERVAL_MS))
        .powf(INTERVAL_EXPONENT);
    let stiffness = MIN_STIFFNESS + ratio * (MAX_STIFFNESS - MIN_STIFFNESS);
    let damping = stiffness.sqrt() * DAMPING_MULTIPLIER;

    SpringParams {
        mass: POS_Y_DEFAULT.mass,
        stiffness,
        damping,
        soft: false,
    }
}

#[derive(Debug, Clone, Copy)]
enum SolverMode {
    Constant {
        to: f64,
    },
    Overdamped {
        to: f64,
        delta: f64,
        leftover: f64,
        w: f64,
    },
    Underdamped {
        to: f64,
        delta: f64,
        leftover: f64,
        dfm: f64,
        dm: f64,
    },
}

impl SolverMode {
    fn from_state(from: f64, velocity: f64, to: f64, params: SpringParams) -> Self {
        let stiffness = params.stiffness.max(1e-6);
        let mass = params.mass.max(1e-6);
        let damping = params.damping.max(0.0);
        let delta = to - from;

        if delta.abs() < 1e-12 && velocity.abs() < 1e-12 {
            return Self::Constant { to };
        }

        let critical = 2.0 * (stiffness * mass).sqrt();
        if params.soft || damping >= critical {
            let w = -(stiffness / mass).sqrt();
            let leftover = -w * delta - velocity;
            Self::Overdamped {
                to,
                delta,
                leftover,
                w,
            }
        } else {
            let wd = (4.0 * mass * stiffness - damping * damping)
                .max(1e-9)
                .sqrt();
            let leftover = (damping * delta - 2.0 * mass * velocity) / wd;
            let dfm = 0.5 * wd / mass;
            let dm = -0.5 * damping / mass;
            Self::Underdamped {
                to,
                delta,
                leftover,
                dfm,
                dm,
            }
        }
    }

    #[inline]
    fn eval(&self, t: f64) -> (f64, f64, f64) {
        let t = t.max(0.0);
        match *self {
            Self::Constant { to } => (to, 0.0, 0.0),
            Self::Overdamped {
                to,
                delta,
                leftover,
                w,
            } => {
                let e = (w * t).exp();
                let pos = to - (delta + t * leftover) * e;
                let c0 = leftover + w * delta;
                let c1 = w * leftover;
                let vel = -(c0 + c1 * t) * e;
                let acc = -(c1 + w * (c0 + c1 * t)) * e;
                (pos, vel, acc)
            }
            Self::Underdamped {
                to,
                delta,
                leftover,
                dfm,
                dm,
            } => {
                let theta = dfm * t;
                let (sin_t, cos_t) = theta.sin_cos();
                let e = (dm * t).exp();
                let pos = to - (cos_t * delta + sin_t * leftover) * e;

                let vel_cos = leftover * dfm + dm * delta;
                let vel_sin = -delta * dfm + dm * leftover;
                let vel = -(vel_cos * cos_t + vel_sin * sin_t) * e;

                let acc_cos = vel_sin * dfm + dm * vel_cos;
                let acc_sin = -vel_cos * dfm + dm * vel_sin;
                let acc = -(acc_cos * cos_t + acc_sin * sin_t) * e;
                (pos, vel, acc)
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct QueuedTarget {
    remaining_secs: f64,
    position: f64,
}

#[derive(Debug, Clone, Copy)]
struct QueuedParams {
    remaining_secs: f64,
    params: SpringParams,
}

/// AMLL 闭式解析阻尼弹簧（支持中途换目标保留速度、交错延迟队列与瞬间吸附）。
#[derive(Debug, Clone)]
pub struct Spring {
    current_position: f64,
    target_position: f64,
    current_time: f64,
    params: SpringParams,
    solver: SolverMode,
    queued_params: Option<QueuedParams>,
    queued_target: Option<QueuedTarget>,
}

impl Spring {
    #[must_use]
    pub fn new(initial: f64, params: SpringParams) -> Self {
        Self {
            current_position: initial,
            target_position: initial,
            current_time: 0.0,
            params,
            solver: SolverMode::Constant { to: initial },
            queued_params: None,
            queued_target: None,
        }
    }

    #[inline]
    #[must_use]
    pub fn position(&self) -> f64 {
        self.current_position
    }

    #[inline]
    #[must_use]
    pub fn target(&self) -> f64 {
        self.target_position
    }

    #[inline]
    #[must_use]
    pub fn params(&self) -> SpringParams {
        self.params
    }

    #[must_use]
    pub fn arrived(&self) -> bool {
        let (_, vel, acc) = self.solver.eval(self.current_time);
        (self.target_position - self.current_position).abs() < 0.01
            && vel.abs() < 0.01
            && acc.abs() < 0.01
            && self.queued_params.is_none()
            && self.queued_target.is_none()
    }

    #[inline]
    #[must_use]
    pub fn is_moving(&self) -> bool {
        !self.arrived()
    }

    /// 立即瞬时吸附至目标位置并清零速度与待执行队列。
    pub fn set_position(&mut self, pos: f64) {
        self.target_position = pos;
        self.current_position = pos;
        self.current_time = 0.0;
        self.solver = SolverMode::Constant { to: pos };
        self.queued_params = None;
        self.queued_target = None;
    }

    /// 设定目标位置（可选交错延迟 `delay_secs`），中途换向保留瞬时速度。
    pub fn set_target(&mut self, target: f64, delay_secs: f64) {
        if delay_secs <= 0.0 {
            if (self.target_position - target).abs() < 0.001 {
                self.queued_target = None;
                return;
            }
            self.queued_target = None;
            self.target_position = target;
            self.reset_solver();
        } else {
            self.queued_target = Some(QueuedTarget {
                remaining_secs: delay_secs,
                position: target,
            });
        }
    }

    /// 更新弹簧物理参数（可选延迟）。
    pub fn update_params(&mut self, params: SpringParams, delay_secs: f64) {
        if delay_secs > 0.0 {
            self.queued_params = Some(QueuedParams {
                remaining_secs: delay_secs,
                params,
            });
            return;
        }

        if (self.params.mass - params.mass).abs() < 1e-9
            && (self.params.damping - params.damping).abs() < 1e-9
            && (self.params.stiffness - params.stiffness).abs() < 1e-9
            && self.params.soft == params.soft
        {
            self.queued_params = None;
            return;
        }

        self.queued_params = None;
        self.params = params;
        self.reset_solver();
    }

    /// 步进 `dt_secs`（调用方应保证外部已钳位 `dt_secs <= 0.033`）。
    pub fn update(&mut self, dt_secs: f64) {
        if !dt_secs.is_finite() || dt_secs < 0.0 {
            return;
        }
        if self.arrived() {
            return;
        }

        self.current_time += dt_secs;
        let (pos, _, _) = self.solver.eval(self.current_time);
        self.current_position = pos;

        if let Some(mut qp) = self.queued_params {
            qp.remaining_secs -= dt_secs;
            if qp.remaining_secs <= 0.0 {
                self.queued_params = None;
                self.update_params(qp.params, 0.0);
            } else {
                self.queued_params = Some(qp);
            }
        }

        if let Some(mut qt) = self.queued_target {
            qt.remaining_secs -= dt_secs;
            if qt.remaining_secs <= 0.0 {
                self.queued_target = None;
                self.set_target(qt.position, 0.0);
            } else {
                self.queued_target = Some(qt);
            }
        }

        if self.arrived() {
            self.set_position(self.target_position);
        }
    }

    fn reset_solver(&mut self) {
        let (_, vel, _) = self.solver.eval(self.current_time);
        self.current_time = 0.0;
        self.solver = SolverMode::from_state(
            self.current_position,
            vel,
            self.target_position,
            self.params,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overdamped_and_underdamped_converge_to_target() {
        let mut under = Spring::new(0.0, POS_Y_DEFAULT);
        under.set_target(120.0, 0.0);
        for _ in 0..360 {
            under.update(1.0 / 120.0);
        }
        assert!(under.arrived());
        assert!((under.position() - 120.0).abs() < 0.02);

        let mut over = Spring::new(
            10.0,
            SpringParams {
                mass: 1.0,
                damping: 30.0,
                stiffness: 100.0,
                soft: true,
            },
        );
        over.set_target(90.0, 0.0);
        for _ in 0..480 {
            over.update(1.0 / 120.0);
        }
        assert!(over.arrived());
        assert!((over.position() - 90.0).abs() < 0.02);
    }

    #[test]
    fn mid_flight_target_change_preserves_velocity_without_discontinuity() {
        let mut s = Spring::new(0.0, POS_Y_DEFAULT);
        s.set_target(200.0, 0.0);
        for _ in 0..12 {
            s.update(1.0 / 240.0);
        }
        let pos_before = s.position();
        let (_, vel_before, _) = s.solver.eval(s.current_time);
        assert!(vel_before > 10.0);

        s.set_target(50.0, 0.0);
        assert!((s.position() - pos_before).abs() < 1e-9);
        let (_, vel_after, _) = s.solver.eval(s.current_time);
        assert!((vel_after - vel_before).abs() < 1e-6);
    }

    #[test]
    fn delayed_target_waits_before_moving() {
        let mut s = Spring::new(0.0, POS_Y_DEFAULT);
        s.set_target(100.0, 0.05);
        for _ in 0..10 {
            s.update(0.004);
        }
        assert!((s.position() - 0.0).abs() < 1e-9);
        for _ in 0..20 {
            s.update(0.004);
        }
        assert!(s.position() > 0.5);
    }

    #[test]
    fn pos_y_policy_matches_amll_curve() {
        assert_eq!(POS_Y_DEFAULT.mass, 1.0);
        assert_eq!(POS_Y_DEFAULT.damping, 15.0);
        assert_eq!(POS_Y_DEFAULT.stiffness, 100.0);
        let seek = pos_y_spring_policy(true, false, Some(200.0), false);
        assert_eq!(seek.mass, 1.0);
        assert_eq!(seek.stiffness, 90.0);
        assert_eq!(seek.damping, 15.0);

        let end = pos_y_spring_policy(false, false, Some(200.0), true);
        assert_eq!(end.stiffness, 140.0);
        assert_eq!(end.damping, 22.0);

        let fast = pos_y_spring_policy(false, false, Some(100.0), false);
        assert!((fast.stiffness - 220.0).abs() < 1e-6);
        assert!((fast.damping - 220.0_f64.sqrt() * 2.2).abs() < 1e-6);

        let slow = pos_y_spring_policy(false, false, Some(800.0), false);
        assert!((slow.stiffness - 170.0).abs() < 1e-6);
    }
}
