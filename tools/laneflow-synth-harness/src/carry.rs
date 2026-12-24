//! 差带余数清除的独立参考判定（#1869，`lf-synth-execution.md` §1）。
//!
//! 微米位置是毫米进度乘 1000 加 `carry_um`。整数几何 §5.1 把差带入口的拍初余数清零，
//! 本拍行程小于该余数时，微米位置减小，整数毫米进度不变。本模块由拍初公开状态、冻结计划
//! 的停止目标与安装 profile 的减速度重算清除条件，不调用 Runtime 的停止求解器。

use laneflow_static_contract::SignalAspect;
use laneflow_traffic_verification::signal::signal_crossing_permission;

use crate::decel::{Observed, RoutePoint};

/// W 族停止线：entry 边末端。
const STOP_LINE: RoutePoint = RoutePoint {
    edge_index: 0,
    progress_mm: 5_130_000,
};

/// 安装 profile 的两档停车减速度（mm/s²）。
#[derive(Clone, Copy, Debug)]
pub(crate) struct Braking {
    pub comfort_mm_s2: u64,
    pub emergency_mm_s2: u64,
}

impl Braking {
    /// `V²/(2b) ≤ room`，按整数交叉乘积精确比较。右侧是整数微米，因此与 §5.1 向上取整
    /// 的 `Φ_b(V) ≤ room` 等价。
    fn stops_within(decel_mm_s2: u64, speed_mm_s: u32, room_um: u64) -> bool {
        let speed = u128::from(speed_mm_s);
        speed * speed * 1_000 <= 2 * u128::from(decel_mm_s2) * u128::from(room_um)
    }

    /// 差带入口：保持档位在整数毫米距离内可停，扣除拍初余数后不可停。
    fn clears_carry(self, before: Observed, distance_mm: u32) -> bool {
        let distance_um = u64::from(distance_mm) * 1_000;
        let Some(room_um) = distance_um.checked_sub(u64::from(before.carry_um)) else {
            return false;
        };
        [self.comfort_mm_s2, self.emergency_mm_s2]
            .into_iter()
            .find(|&decel| Self::stops_within(decel, before.speed_mm_s, distance_um))
            .is_some_and(|decel| !Self::stops_within(decel, before.speed_mm_s, room_um))
    }

    /// 拍初信号不许可过门时，停止线是本拍的停止目标。
    pub(crate) fn stop_line(
        self,
        aspect_before: SignalAspect,
        before: Observed,
    ) -> Option<RoutePoint> {
        let distance_mm = STOP_LINE.progress_mm.checked_sub(before.progress_mm)?;
        (before.edge_index == STOP_LINE.edge_index
            && signal_crossing_permission(
                aspect_before,
                before.speed_mm_s,
                distance_mm,
                self.emergency_mm_s2,
            )
            .is_err())
        .then_some(STOP_LINE)
    }

    /// 微米位置减小是否由差带余数清除造成。只看同一 route occurrence 上的目标：行程不足
    /// 1 mm 时速度很低，差带入口离目标只有几毫米，不会跨边。
    pub(crate) fn permits_retreat(
        self,
        before: Observed,
        after: Observed,
        targets: [Option<RoutePoint>; 3],
    ) -> bool {
        before.edge_index == after.edge_index
            && before.progress_mm <= after.progress_mm
            && targets.into_iter().flatten().any(|target| {
                target.edge_index == before.edge_index
                    && target
                        .progress_mm
                        .checked_sub(before.progress_mm)
                        .is_some_and(|distance_mm| self.clears_carry(before, distance_mm))
            })
    }
}

#[cfg(test)]
mod tests {
    use laneflow_runtime::VehicleStatus;

    use super::*;

    const W: Braking = Braking {
        comfort_mm_s2: 2_000,
        emergency_mm_s2: 6_000,
    };

    fn at(edge_index: u32, progress_mm: u32, carry_um: u16, speed_mm_s: u32) -> Observed {
        Observed {
            status: VehicleStatus::Active,
            edge_index,
            progress_mm,
            carry_um,
            speed_mm_s,
        }
    }

    fn permits(aspect: SignalAspect, before: Observed, after: Observed) -> bool {
        W.permits_retreat(before, after, [W.stop_line(aspect, before), None, None])
    }

    #[test]
    fn full_window_samples_before_a_red_stop_line_are_accepted() {
        // 主线 `5ed92ee4e` 上 W1–W3 一万辆完整窗口各自的首个样本：
        // 拍初余数与速度，拍末余数与速度；整数毫米进度都是 5 129 999。
        for (carry, speed, next_carry, next_speed) in [
            (959, 22, 520, 43),
            (997, 6, 676, 35),
            (995, 7, 291, 29),
            (934, 28, 841, 23),
            (791, 50, 680, 35),
            (983, 14, 742, 31),
        ] {
            let before = at(0, 5_129_999, carry, speed);
            let after = at(0, 5_129_999, next_carry, next_speed);
            assert!(
                permits(SignalAspect::Red, before, after),
                "carry={carry} speed={speed}"
            );
            // 绿灯许可过门，停止线不是停止目标。
            assert!(!permits(SignalAspect::Green, before, after));
        }
    }

    #[test]
    fn carry_band_boundary_is_exact_in_both_braking_levels() {
        let red = |carry, speed| {
            permits(
                SignalAspect::Red,
                at(0, 5_129_999, carry, speed),
                at(0, 5_129_999, 0, 0),
            )
        };
        // 舒适档：28²/(2·2) = 196 µm，剩余 1 000 − 804 = 196 µm 仍可停，不清除余数。
        assert!(!red(804, 28));
        assert!(red(805, 28));
        // 舒适档需 2 500 µm，不可停；紧急档需 833.3 µm。
        assert!(!red(166, 100));
        assert!(red(167, 100));
        // 两档都不可停：本拍不负保持义务，不清除余数。
        assert!(!red(999, 110));
    }

    #[test]
    fn retreat_outside_the_carry_band_is_rejected() {
        let before = at(0, 5_129_999, 934, 28);
        // 整数毫米进度减小、跨边倒退。
        assert!(!permits(
            SignalAspect::Red,
            before,
            at(0, 5_129_998, 999, 23)
        ));
        assert!(!permits(
            SignalAspect::Red,
            at(1, 0, 934, 28),
            at(0, 5_129_999, 841, 23)
        ));
        // 离停止线较远时余数不影响可停性。
        assert!(!permits(
            SignalAspect::Red,
            at(0, 5_129_900, 934, 28),
            at(0, 5_129_900, 841, 23)
        ));
        // 黄灯下紧急档也停不住，信号许可过门，停止线不是停止目标。
        assert_eq!(
            W.stop_line(SignalAspect::Yellow, at(0, 5_129_999, 999, 110)),
            None
        );
        assert_eq!(W.stop_line(SignalAspect::Yellow, before), Some(STOP_LINE));
    }

    #[test]
    fn exit_edge_targets_apply_only_on_their_own_occurrence() {
        let entrance = Some(RoutePoint {
            edge_index: 1,
            progress_mm: 5_000,
        });
        let after = at(1, 4_999, 841, 23);
        let before = at(1, 4_999, 934, 28);
        assert!(W.permits_retreat(before, after, [None, entrance, None]));
        assert!(W.permits_retreat(before, after, [None, None, entrance]));
        assert!(!W.permits_retreat(before, after, [None; 3]));
        // 同样的进度在 entry 边上与该入口无关；越过入口后也不再是目标。
        assert!(!W.permits_retreat(
            at(0, 4_999, 934, 28),
            at(0, 4_999, 841, 23),
            [None, entrance, None]
        ));
        assert!(!W.permits_retreat(
            at(1, 5_001, 934, 28),
            at(1, 5_001, 841, 23),
            [None, entrance, None]
        ));
    }
}
