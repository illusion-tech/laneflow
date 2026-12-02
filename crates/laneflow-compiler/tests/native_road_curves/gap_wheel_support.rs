use super::*;
use crate::lane_gaps::source;
use laneflow_static_network::{BoundaryOwner, CorridorElement};

// 右轮在 100 mm 间隔中央，左轮在标称路幅内。前轮比后轮向前 2.60 m。
fn stationary_tracks(n: &SharedNetworkRevision, rear: f64) -> TrackOutcome {
    let q = query(
        n,
        RearAxleLine {
            start_xz_m: [-0.85, rear],
            heading_xz: [0., 1.],
            length_mm: 0,
        },
    );
    n.wheel_tracks(&q, LIMITS, TRACK_WORK_LIMIT).outcome
}

#[test]
fn wheel_tracks_distinguish_both_gap_endpoint_bands_from_definite_overrun() {
    let span = [BoundaryStation::Fixed(20.), BoundaryStation::Fixed(40.)];
    let artifact = publish(
        &compile_saved(&source(0.100, &[("paved", span)], 3)).unwrap(),
        "gap-wheel-support",
    );
    for spatial in [
        SpatialBuildOption::Omit,
        SpatialBuildOption::RetainAvailable,
    ] {
        let n = load_network(&artifact, spatial);
        let corridor = RoadCorridorOrdinal::from_raw(0);
        let CorridorElement::RoadSection(section) =
            n.traffic().relations().corridor_elements(corridor).unwrap()[0]
        else {
            unreachable!()
        };
        let (_, rows) = n
            .lane_gap(BoundaryOwner::Section(section), 0)
            .unwrap()
            .unwrap();
        assert_eq!(rows[0].stations_mm, [20_000, 40_000]);
        assert_eq!(rows[0].errors_mm, [1, 1]);

        for (rear, wheel) in [(19.999, Wheel::RearRight), (37.401, Wheel::FrontRight)] {
            assert_eq!(
                stationary_tracks(&n, rear),
                TrackOutcome::Unproven {
                    reason: Failure::Footprint(wheel),
                    range_mm: [0, 0],
                },
                "rear = {rear}"
            );
        }
        assert!(matches!(
            stationary_tracks(&n, 30.),
            TrackOutcome::Covered(_)
        ));
        for (rear, expected) in [(19.990, Wheel::RearRight), (37.410, Wheel::FrontRight)] {
            let outcome = stationary_tracks(&n, rear);
            assert!(
                matches!(outcome,
                    TrackOutcome::Outside { wheel, at_mm: [0, 0], overrun_lower_mm: Some(1..=50) }
                    if wheel == expected
                ),
                "rear = {rear}: {outcome:?}"
            );
        }
    }
}
