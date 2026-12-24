//! 前方约束对本拍终速的归约：限速目标的整数求解，与停止目标的精确 f32 求根。
//! 路线发现与排序属于 Runtime。

use crate::hold::{LimitHold, braking_distance_to_speed_um, decel_step, delta_ms, trapezoid_um};

/// 全部列属于同一物理行范围；每行给出一处前方更低限速。
pub struct LimitInput<'a> {
    pub speed_mm_s: &'a [u32],
    pub carry_um: &'a [u16],
    pub distance_mm: &'a [u32],
    pub limit_mm_s: &'a [u32],
    pub comfort_decel: &'a [f32],
    pub emergency_decel: &'a [f32],
}

/// 在原位提案速度列施加本轮约束。
pub struct LimitOutput<'a> {
    pub next_speed_m_s: &'a mut [f32],
    /// 各轮累积的提交约束，由完成阶段消费。
    pub hold: &'a mut [LimitHold],
    /// 工作掩码；一轮后只保留还须读取更远限速下降的行。
    pub active: &'a mut [bool],
}

/// 归约前方更低限速所需的拍初状态。
#[derive(Clone, Copy, Debug)]
pub struct LimitState {
    pub speed_mm_s: u32,
    pub carry_um: u16,
    pub comfort_decel: f32,
    pub emergency_decel: f32,
    pub delta_s: f32,
}

/// 筛选用的速度余量（m/s）：覆盖终速进位到整数 mm/s 后增加的制动距离。
pub(crate) const LIMIT_SPEED_SLACK: f32 = 0.001;
/// 筛选用的距离余量（m）：覆盖拍初余数、行程进位与平方差的 f32 舍入。
pub(crate) const LIMIT_DISTANCE_SLACK: f32 = 0.003;
/// 筛选用的比例余量：覆盖各项 f32 舍入。
pub(crate) const LIMIT_RELATIVE_SLACK: f32 = 1.0 + 1.0 / (1 << 16) as f32;

/// 本拍以不超过 `peak` 的速度行驶，再以舒适减速度降到 `limit` 所需距离的上界。
/// 向量后端逐式同序。
fn limit_reach_m(peak_m_s: f32, limit_m_s: f32, comfort_decel: f32, delta_s: f32) -> f32 {
    let peak = peak_m_s + LIMIT_SPEED_SLACK;
    let braking = (peak * peak - limit_m_s * limit_m_s).max(0.0) / (2.0 * comfort_decel);
    (peak * delta_s + braking) * LIMIT_RELATIVE_SLACK + LIMIT_DISTANCE_SLACK
}

/// 限速目标的制动前视窗（m）。`peak` 不低于拍初速度与候选终速时，窗外的更低限速
/// 不影响本拍终速，也不产生提交约束；结果随 `peak` 单调不减。
#[must_use]
pub fn limit_window_m(peak_m_s: f32, comfort_decel: f32, delta_s: f32) -> f32 {
    limit_reach_m(peak_m_s, 0.0, comfort_decel, delta_s)
}

/// 整数几何 §5.2 的限速目标：按拍初状态取保持档位，把候选终速降到满足提交判据的
/// 最高整数速度，并累积提交约束。返回 `false` 表示该处与更远处都在制动前视窗外。
///
/// 提交约束只取决于拍初状态：候选已不高于限速时无需再降低终速，但仍须清除差带余数。
/// 写回的终速经就近舍入或向零取整都还原为所求整数。
///
/// 同一车辆的多处下降按路线顺序逐处调用，`next_m_s` 与 `hold` 在各次调用间传递。
#[must_use]
pub fn reduce_for_limit(
    state: &LimitState,
    distance_mm: u32,
    limit_mm_s: u32,
    next_m_s: &mut f32,
    hold: &mut LimitHold,
) -> bool {
    let next = *next_m_s;
    if distance_mm == 0 {
        *next_m_s = next.min(emergency_approach_m_s(state, limit_mm_s));
        return true;
    }
    let limit = limit_mm_s as f32 / 1_000.0;
    let distance = distance_mm as f32 / 1_000.0;
    let peak = next.max(state.speed_mm_s as f32 / 1_000.0);
    if distance > limit_window_m(peak, state.comfort_decel, state.delta_s) {
        return false;
    }
    if limit < peak && distance <= limit_reach_m(peak, limit, state.comfort_decel, state.delta_s) {
        *next_m_s = solve_limit(state, distance_mm, limit_mm_s, next, hold);
    }
    true
}

/// 整数速度的 m/s 值。`f32` 商可能略低于真值，向零取整会少 1 mm/s，此时取相邻的较大值。
/// 适用于合法速度域。
fn speed_m_s(speed_mm_s: u32) -> f32 {
    let value = speed_mm_s as f32 / 1_000.0;
    if f64::from(value) * 1_000.0 < f64::from(speed_mm_s) {
        value.next_up()
    } else {
        value
    }
}

/// 紧急档也不能在边界前降到限速时的终速：按紧急减速度制动，不低于限速。是否越过边界
/// 由最终行程决定，越过边界的一拍由提交阶段把速度收到所越过各边的限速（整数几何 §5.2）。
fn emergency_approach_m_s(state: &LimitState, limit_mm_s: u32) -> f32 {
    let step = decel_step(state.emergency_decel, delta_ms(state.delta_s))
        .map_or(0, |step| u32::try_from(step.ceil).unwrap_or(u32::MAX));
    speed_m_s(state.speed_mm_s.saturating_sub(step).max(limit_mm_s))
}

fn solve_limit(
    state: &LimitState,
    distance_mm: u32,
    limit_mm_s: u32,
    next: f32,
    hold: &mut LimitHold,
) -> f32 {
    let speed = state.speed_mm_s;
    let distance_um = u64::from(distance_mm) * 1_000;
    let tier = [state.comfort_decel, state.emergency_decel]
        .into_iter()
        .map(|decel| {
            (
                decel,
                braking_distance_to_speed_um(speed, limit_mm_s, decel),
            )
        })
        .find(|&(_, braking)| braking <= distance_um);
    let Some((decel, braking)) = tier else {
        return next.min(emergency_approach_m_s(state, limit_mm_s));
    };
    let mut room = distance_um;
    if *hold != LimitHold::HeldClearsCarry {
        let remaining = distance_um - u64::from(state.carry_um);
        if braking <= remaining {
            *hold = LimitHold::Held;
            room = remaining;
        } else {
            *hold = LimitHold::HeldClearsCarry;
        }
    }
    let delta_ms = delta_ms(state.delta_s);
    let fits = |candidate: u32| {
        candidate <= limit_mm_s
            || trapezoid_um(speed, candidate, delta_ms)
                .checked_add(braking_distance_to_speed_um(candidate, limit_mm_s, decel))
                .is_some_and(|cost| cost <= room)
    };
    let top = (f64::from(next) * 1_000.0).round_ties_even() as u32;
    if fits(top) {
        return next;
    }
    // 实数判据 `(V + q)·Δt/2 + (q² − L²)/(2b) = room` 的正根；只用来缩短查找。
    let step = f64::from(decel) * f64::from(delta_ms);
    let constant = step * f64::from(speed)
        - f64::from(limit_mm_s) * f64::from(limit_mm_s)
        - 2.0 * f64::from(decel) * room as f64;
    let estimate = ((step * step - 4.0 * constant).sqrt() - step) / 2.0;
    speed_m_s(highest_fitting(limit_mm_s, top, estimate as u32, fits))
}

/// 判据随取值单调，`low` 满足、`high` 不满足时，返回满足判据的最大整数。
/// 先核对估计值附近的几格，其余由二分完成；结果与估计值无关。
fn highest_fitting(mut low: u32, mut high: u32, estimate: u32, fits: impl Fn(u32) -> bool) -> u32 {
    let mut probe = estimate;
    let mut probes = 3;
    while high - low > 1 {
        let middle = if probes > 0 && probe > low && probe < high {
            probes -= 1;
            probe
        } else {
            low + (high - low) / 2
        };
        if fits(middle) {
            low = middle;
            probe = middle + 1;
        } else {
            high = middle;
            probe = middle - 1;
        }
    }
    low
}

pub(super) fn limit_scalar(
    input: &LimitInput<'_>,
    output: &mut LimitOutput<'_>,
    row: usize,
    delta_s: f32,
) {
    if !output.active[row] {
        return;
    }
    output.active[row] = reduce_for_limit(
        &LimitState {
            speed_mm_s: input.speed_mm_s[row],
            carry_um: input.carry_um[row],
            comfort_decel: input.comfort_decel[row],
            emergency_decel: input.emergency_decel[row],
            delta_s,
        },
        input.distance_mm[row],
        input.limit_mm_s[row],
        &mut output.next_speed_m_s[row],
        &mut output.hold[row],
    );
}

/// 根代回约束失败时的确定性安全方向微降系数（f32 舍入可让正根越界
/// ~1 ULP；直接弃根退到 floor 会让停在目标前几十毫米的车永久不动——
/// 8 mm 卡死回归）。两级覆盖约 1e-6 与 1e-3 相对越界。
pub(crate) const ROOT_SHRINK_SOFT: f32 = 1.0 - 1.0 / (1 << 20) as f32;
pub(crate) const ROOT_SHRINK_HARD: f32 = 1.0 - 1.0 / (1 << 10) as f32;

/// 停止目标制动约束的精确 f32 二次解；无可行解时返回 None。
///
/// 可行域同时约束本拍位移（含拍内停稳分支）与后续制动，以及本拍减速上界
/// `u >= max(0, v - b*dt)`（终速在零处饱和，仅检查终速无法约束实际减速度；
/// 停稳分支由档位减速度承担同一义务）。候选 `next` 低于该档下界时域为空，
/// 由调用方级联到更低档或具名投影；本函数不抬高候选。
pub fn max_next_speed_for_stop(
    current: f32,
    next: f32,
    delta: f32,
    distance: f32,
    decel: f32,
) -> Option<f32> {
    if decel <= 0.0 || delta <= 0.0 {
        return None;
    }
    let floor = (current - decel * delta).max(0.0);
    if floor > next || !stop_constraint_holds(current, floor, delta, distance, decel) {
        return None;
    }
    let b_dt = decel * delta;
    let constant = decel * current * delta - 2.0 * decel * distance;
    let discriminant = b_dt * b_dt - 4.0 * constant;
    let quadratic = if discriminant >= 0.0 {
        ((-b_dt + discriminant.sqrt()) / 2.0).min(next)
    } else {
        f32::NEG_INFINITY
    };
    let mut best = 0.0_f32;
    if quadratic > 0.0 {
        // 根代回失败时按确定性的安全方向微降重试；三级候选与 SIMD 逐位
        // 同序。全部失败才回落到 floor。
        let holds =
            |candidate: f32| stop_constraint_holds(current, candidate, delta, distance, decel);
        let soft = quadratic * ROOT_SHRINK_SOFT;
        let hard = quadratic * ROOT_SHRINK_HARD;
        let corrected = if holds(quadratic) {
            quadratic
        } else if holds(soft) {
            soft
        } else if holds(hard) {
            hard
        } else {
            f32::NEG_INFINITY
        };
        if corrected > 0.0 {
            best = best.max(corrected);
        }
    }
    // floor 已验证可行且约束左侧随 u 单调不减，可行最大值不低于 floor。
    best = best.max(floor);
    stop_constraint_holds(current, best, delta, distance, decel).then_some(best.min(next))
}

/// 相同 f32 运算顺序的可行性判定，供摆放、标量预览和向量差分使用。
///
/// 拍内停稳（终速为 0 且档位减速度足以本拍停住）时，位移用与
/// vehicle-following §11.1 一致的实际加速度停车分支 `v^2/(2b)`；
/// 未停稳用梯形积分。
pub fn stop_constraint_holds(
    current: f32,
    next: f32,
    delta: f32,
    distance: f32,
    decel: f32,
) -> bool {
    let travel = if next <= 0.0 && current <= decel * delta {
        (current * current) / (2.0 * decel)
    } else {
        0.5 * (current + next) * delta
    };
    let braking = (next * next) / (2.0 * decel);
    travel + braking <= distance
}
