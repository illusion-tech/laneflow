use std::{alloc::System, hint::black_box};

use laneflow_static_network::RouteStep;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[path = "support/compiled_fixture.rs"]
mod compiled_fixture;
#[path = "support/route_steps_fixture.rs"]
mod route_steps_fixture;

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

fn main() {
    let mut args = libtest_mimic::Arguments::from_args();
    // 同一进程的分配计数由测试主线程独占。
    args.test_threads = Some(1);
    let test =
        libtest_mimic::Trial::test("route_steps_create_and_exhaust_without_allocating", || {
            let revision = route_steps_fixture::junction(false, None);
            let entry = route_steps_fixture::ordinal(&revision, "entry");
            let freight = route_steps_fixture::ordinal(&revision, "freight");
            let traffic = revision.traffic();
            let body =
                Some(laneflow_static_contract::VehicleDimensions::new(1900, 4500, 750).unwrap());
            for (class, dimensions, expected) in [
                (Some(freight), None, (2, 1, 5)),
                (None, None, (2, 3, 9)),
                (Some(freight), body, (2, 1, 5)),
                (None, body, (2, 3, 9)),
            ] {
                let mut ordinary = 0;
                let mut maneuvers = 0;
                let mut appended = 0;
                let region = Region::new(GLOBAL);
                for step in traffic
                    .route_steps(black_box(entry), black_box(class), black_box(dimensions))
                    .unwrap()
                {
                    match black_box(step) {
                        RouteStep::Ordinary(_) => ordinary += 1,
                        RouteStep::Maneuver { append_edges, .. } => {
                            maneuvers += 1;
                            appended += append_edges.len();
                        }
                    }
                }
                let stats = region.change();
                assert_eq!((ordinary, maneuvers, appended), expected);
                assert_eq!(
                    (stats.allocations, stats.reallocations),
                    (0, 0),
                    "{class:?}"
                );
            }
            Ok(())
        });
    libtest_mimic::run(&args, vec![test]).exit();
}
