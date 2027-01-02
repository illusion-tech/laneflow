//! 仅本测试线程的第 n 次非空预留使用不可表示的容量。走真实 try_reserve_exact
//! 错误分支，不耗尽主机内存，不改变分配器，也不影响同时运行的其他测试。
use super::*;
use laneflow_compiler::road_editing::{
    RoadEditingCurveProgram, RoadEditingCurveSegment, RoadEditingPoint3,
};
use laneflow_static_network::{
    SpatialBuildOption,
    vehicle::{CorridorTrace, RearAxleTrace},
};
use std::{cell::Cell, num::NonZeroUsize};

thread_local! {
    static REMAINING: Cell<usize> = const {Cell::new(0)};
}

pub(crate) fn capacity(count: usize) -> usize {
    let left = REMAINING.get();
    if count != 0 && left != 0 {
        REMAINING.set(left - 1);
        if left == 1 {
            return usize::MAX;
        }
    }
    count
}

// 逐次走到本次执行的最后一处分配。到达故障点后即使其他线程成功，也不能交回残缺报告。
fn every_reservation<T: std::fmt::Debug>(mut run: impl FnMut() -> Result<T, Error>) -> T {
    for n in 1..=128 {
        REMAINING.set(n);
        let result = run();
        if REMAINING.replace(0) > 0 {
            assert!(n > 1);
            return result.unwrap();
        }
        assert_eq!(result.unwrap_err(), Error::Allocation, "第 {n} 次预留");
    }
    panic!("未走完全部预留")
}

#[test]
fn failed_reservations_leave_full_and_reused_window_reports_intact() {
    let curve = RoadEditingCurveProgram::try_new_with_tangent(
        RoadEditingPoint3::try_new(0., 0., 0.).unwrap(),
        vec![RoadEditingCurveSegment::circular_arc(99., 100., 0.).unwrap()],
        Some([0., 1.]),
    )
    .unwrap();
    let net = fixture::curve_road(curve, SpatialBuildOption::Omit, &[], false, false);
    let stop = Cancellation::default();
    let requirements = every_reservation(|| basic_requirements(&net, &stop));
    let mut t = fixture::trial(&net);
    t.track.trace = RearAxleTrace::Corridor(CorridorTrace {
        stations_mm: [10_000, 89_000],
        from_m: [0.; 2],
        to_m: [0.; 2],
    });
    t.body.half_width_m = 0.95;
    t.surroundings.as_mut().unwrap().interior_m = [[-300., 300.]; 3];
    let mut trials = [t; 2];
    trials[1].key.journey = 2;
    let edge = net
        .traffic()
        .relations()
        .authoring_edge_chain(t.track.traversable_lanes[0])
        .unwrap()[0];
    assert!(requirements.contains(&Requirement::Edge(edge)));
    let visits = [Visit {
        edge,
        travel_mm: [0, 79_000],
        incoming: None,
    }];
    let journeys = trials.map(|t| Journey {
        key: t.key,
        visits: &visits,
    });
    let plan = FullNetwork {
        revision: net.network_revision(),
        fleet: &[coverage::target_of(&t)],
        trials: &trials,
        journeys: &journeys,
        required: &[],
    };
    let request = Request::Full(&plan);
    let prepare_job = || prepare(&net, request, RequestLimits::MAX, &stop);
    let cold = every_reservation(|| prepare_job()?.run(NonZeroUsize::MIN));
    assert!(cold.motions(0).unwrap()[0].windows.is_some());
    let parallel = every_reservation(|| prepare_job()?.run(NonZeroUsize::new(2).unwrap()));
    assert_eq!(parallel.entries(), cold.entries());
    assert_eq!(parallel.workers(), 2);
    let before = cold.entries().to_vec();
    let baseline = Some(Baseline {
        network: &net,
        report: &cold,
    });
    for workers in [1, 2] {
        let warm = every_reservation(|| {
            prepare_job()?.run_affected(baseline, NonZeroUsize::new(workers).unwrap())
        });
        assert_eq!(warm.workers(), workers);
        assert_eq!(cold.entries(), before);
        assert_eq!(warm.entries(), before);
        assert_eq!(warm.coverage(), cold.coverage());
        for (i, item) in warm.execution().iter().enumerate() {
            assert_eq!(item.action, Action::Reused { previous: i });
            assert_eq!(warm.motions(i), cold.motions(i));
        }
    }
}
