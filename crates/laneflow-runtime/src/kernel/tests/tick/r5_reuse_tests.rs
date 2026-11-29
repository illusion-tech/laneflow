use super::*;
use crate::kernel::waiting::WaitingStopConstraint;

/// R5-1 复审修回归：stop 与缓存 waiting_stop 相同（远端速度目标已被
/// 覆盖）不能证明较近的 constraint 屏障未被越过——必须拒绝复用并重算
/// （评审复现：近屏障 C 未授权，车被复用预览后提交到 C 门后）。
#[test]
fn matching_far_stop_does_not_bypass_the_nearer_barrier() {
    let far = WaitingStopConstraint {
        distance: BoundedDistance::Finite(3_010),
        hop: 4,
    };
    let near = WaitingStopConstraint {
        distance: BoundedDistance::Finite(510),
        hop: 2,
    };
    let mut world = crate::kernel::waiting::tests::multi_gate_world(1);
    world.state.rebuild_occupancy_index().unwrap();
    let state = world.vehicle(world.state.derived.active_order[0]).unwrap();
    let preview = MotionPreview {
        next: state.into(),
        waiting_stop: Some(far),
        conflict_stop: None,
        bounds: MotionBounds::Travel {
            meters: 0.1,
            proposed_mm: 2_326,
            committed_mm: 2_326,
            exhausted: false,
            window_mm: 0,
        },
    };
    let barrier = ResourceBarrier {
        constraint: near,
        stop: Some(far),
    };
    assert!(
        preview.reuse(Some(far), Some(barrier)).is_none(),
        "近屏障在提案范围内：stop 匹配缓存也不得复用"
    );
}
