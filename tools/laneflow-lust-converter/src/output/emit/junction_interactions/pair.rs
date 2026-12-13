//! 完整有向路径之间的来源/发布交会与名义路幅比较。

use crate::output::proximity::{self, Lane, Meeting, MeetingKind, Rejection};

/// 由完整来源拓扑和请求矩阵证明。位置相等本身不赋予端接或横穿资格。
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct PairTopology {
    pub(super) shared_start: bool,
    pub(super) shared_end: bool,
    pub(super) a_then_b: bool,
    pub(super) b_then_a: bool,
    pub(super) source_conflict: bool,
    pub(super) shared_approach_chords: [usize; 2],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::output::emit) enum PairRejection {
    Geometry(Rejection),
    UnprovenEndpoint(MeetingKind),
    UnprovenSourceCrossing,
}

impl PairRejection {
    /// 这类拒绝在报告中的稳定类别。
    pub(in crate::output::emit) fn code(self) -> crate::RejectionCode {
        use crate::RejectionCode as Code;
        match self {
            Self::Geometry(Rejection::CreatedContact) => Code::InteractionCreatedContact,
            Self::Geometry(Rejection::NewOverlap) => Code::InteractionNewOverlap,
            Self::Geometry(Rejection::ChangedMeetings) => Code::InteractionChangedMeetings,
            Self::Geometry(Rejection::ChangedCoverage) => Code::InteractionChangedCoverage,
            Self::Geometry(Rejection::Unproven) | Self::UnprovenEndpoint(_) => {
                Code::InteractionUnproven
            }
            Self::Geometry(Rejection::Budget) => Code::InteractionBudget,
            Self::Geometry(Rejection::InvalidGeometry) => Code::InteractionInvalidGeometry,
            Self::UnprovenSourceCrossing => Code::InteractionUnprovenCrossing,
        }
    }
}

fn spend(work: &mut usize, count: usize) -> Result<(), PairRejection> {
    *work = work
        .checked_sub(count)
        .ok_or(PairRejection::Geometry(Rejection::Budget))?;
    Ok(())
}

/// 返回两版完整轨迹上的归一化站位。调用方用相同轨迹合并跨邻道的交会
/// 次序；若调用方已切去共同边，须另检查共同边与各独立段的空间关系。
/// 两侧 `Lane::width_m` 是各自来源的全轨迹宽度，制品宽度须分别提供。
pub(super) fn compare_pair(
    a: Lane<'_>,
    b: Lane<'_>,
    published_widths: [f64; 2],
    topology: PairTopology,
    work: &mut usize,
) -> Result<Vec<Meeting>, PairRejection> {
    // 先证明来源、发布的交会数目、方向、两侧顺序和名义路幅接触范围。
    // 即便双方来源请求互证，也不能以此跳过已有几何对应。
    let comparison = proximity::pair_with_shared_approach(
        a,
        b,
        published_widths,
        topology.shared_approach_chords,
        work,
    )
    .map_err(PairRejection::Geometry)?;
    spend(work, comparison.meetings.len() + 1)?;
    let mut witnessed = PairTopology::default();
    for event in &comparison.meetings {
        let (station, authorized, seen) = match event.kind {
            MeetingKind::Crossing => {
                if !topology.source_conflict {
                    return Err(PairRejection::UnprovenSourceCrossing);
                }
                continue;
            }
            MeetingKind::Split => ([0., 0.], topology.shared_start, &mut witnessed.shared_start),
            MeetingKind::Merge => ([1., 1.], topology.shared_end, &mut witnessed.shared_end),
            MeetingKind::Join if event.source == [1., 0.] => {
                ([1., 0.], topology.a_then_b, &mut witnessed.a_then_b)
            }
            MeetingKind::Join => ([0., 1.], topology.b_then_a, &mut witnessed.b_then_a),
        };
        // 共用来源车道的分流位置由交会证明绑定到各版共用段末端。
        let at_shared_approach_end =
            event.kind == MeetingKind::Split && topology.shared_approach_chords != [0; 2];
        if !authorized
            || *seen
            || (!at_shared_approach_end && (event.source != station || event.published != station))
            || event.source_error != [0.; 2]
            || event.published_error != [0.; 2]
        {
            return Err(PairRejection::UnprovenEndpoint(event.kind));
        }
        *seen = true;
    }
    for (kind, expected, seen) in [
        (
            MeetingKind::Split,
            topology.shared_start,
            witnessed.shared_start,
        ),
        (
            MeetingKind::Merge,
            topology.shared_end,
            witnessed.shared_end,
        ),
        (MeetingKind::Join, topology.a_then_b, witnessed.a_then_b),
        (MeetingKind::Join, topology.b_then_a, witnessed.b_then_a),
    ] {
        if expected && !seen {
            return Err(PairRejection::UnprovenEndpoint(kind));
        }
    }
    Ok(comparison.meetings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: f64, z: f64) -> [f64; 3] {
        [x, 0., z]
    }

    fn lane<'a>(source: &'a [[f64; 3]], published: &'a [[f64; 3]]) -> Lane<'a> {
        Lane {
            source,
            published,
            width_m: 1.0,
        }
    }

    fn compare_same_width(
        a: Lane<'_>,
        b: Lane<'_>,
        topology: PairTopology,
        work: &mut usize,
    ) -> Result<Vec<Meeting>, PairRejection> {
        compare_pair(a, b, [a.width_m, b.width_m], topology, work)
    }

    const SOURCE_CONFLICT: PairTopology = PairTopology {
        shared_start: false,
        shared_end: false,
        a_then_b: false,
        b_then_a: false,
        source_conflict: true,
        shared_approach_chords: [0; 2],
    };

    #[test]
    fn requires_a_proven_source_conflict_and_matches_full_path_stations() {
        let a = [p(-8., 0.), p(0., 0.), p(8., 0.), p(12., 0.)];
        let b = [p(2., -8.), p(2., 8.)];
        let (a, b) = (lane(&a, &a), lane(&b, &b));
        assert_eq!(
            compare_same_width(a, b, PairTopology::default(), &mut 10_000),
            Err(PairRejection::UnprovenSourceCrossing)
        );
        let mut work = 10_000;
        let meetings = compare_same_width(a, b, SOURCE_CONFLICT, &mut work).unwrap();
        assert_eq!(meetings.len(), 1);
        assert_eq!(meetings[0].kind, MeetingKind::Crossing);
        assert_eq!(meetings[0].source, [0.5, 0.5]);
        assert_eq!(meetings[0].published, [0.5, 0.5]);
        let spent = 10_000 - work;
        let mut exact = spent;
        assert_eq!(
            compare_same_width(a, b, SOURCE_CONFLICT, &mut exact),
            Ok(meetings)
        );
        assert_eq!(exact, 0);
        assert_eq!(
            compare_same_width(a, b, SOURCE_CONFLICT, &mut (spent - 1)),
            Err(PairRejection::Geometry(Rejection::Budget))
        );
    }

    #[test]
    fn source_conflict_does_not_license_a_new_crossing_or_added_contact() {
        let a = [p(-10., 0.), p(10., 0.)];
        let separate = [p(20., -4.), p(20., 4.)];
        let crossing = [p(0., -4.), p(0., 4.)];
        let extra_contact = [crossing[0], p(0., 0.6), p(8., 0.7), crossing[1]];
        let a = lane(&a, &a);
        assert!(
            compare_same_width(
                a,
                lane(&separate, &separate),
                PairTopology::default(),
                &mut 5_000
            )
            .unwrap()
            .is_empty()
        );
        assert_eq!(
            compare_same_width(a, lane(&separate, &crossing), SOURCE_CONFLICT, &mut 5_000),
            Err(PairRejection::Geometry(Rejection::ChangedMeetings))
        );
        assert_eq!(
            compare_same_width(
                a,
                lane(&crossing, &extra_contact),
                SOURCE_CONFLICT,
                &mut 5_000
            ),
            Err(PairRejection::Geometry(Rejection::NewOverlap))
        );
    }

    #[test]
    fn rejects_a_crossing_order_reversal_on_a_whole_path() {
        let a = [p(-12., 0.), p(12., 0.)];
        let b = [
            p(-9., -4.),
            p(-9., 4.),
            p(0., 4.),
            p(0., -4.),
            p(9., -4.),
            p(9., 4.),
        ];
        let reversed_crossings = b.map(|[x, y, z]| [-x, y, z]);
        let a = lane(&a, &a);
        assert_eq!(
            compare_same_width(a, lane(&b, &b), SOURCE_CONFLICT, &mut 10_000)
                .unwrap()
                .len(),
            3
        );
        assert_eq!(
            compare_same_width(
                a,
                lane(&b, &reversed_crossings),
                SOURCE_CONFLICT,
                &mut 10_000
            ),
            Err(PairRejection::Geometry(Rejection::ChangedMeetings))
        );
    }

    #[test]
    fn exact_endpoint_contact_requires_the_correct_source_relation() {
        let a = [p(-10., 0.), p(0., 0.)];
        let b = [a[1], p(10., 0.)];
        let c = [a[0], p(-4., 3.)];
        let a = lane(&a, &a);
        let b = lane(&b, &b);
        let c = lane(&c, &c);
        let later = PairTopology {
            a_then_b: true,
            ..PairTopology::default()
        };
        let earlier = PairTopology {
            b_then_a: true,
            ..PairTopology::default()
        };
        let shared = PairTopology {
            shared_start: true,
            ..PairTopology::default()
        };
        assert_eq!(
            compare_same_width(a, b, later, &mut 5_000).unwrap()[0].published,
            [1., 0.]
        );
        assert_eq!(
            compare_same_width(b, a, earlier, &mut 5_000).unwrap()[0].published,
            [0., 1.]
        );
        assert_eq!(
            compare_same_width(a, c, shared, &mut 5_000).unwrap()[0].kind,
            MeetingKind::Split
        );
        assert_eq!(
            compare_same_width(a, b, earlier, &mut 5_000),
            Err(PairRejection::UnprovenEndpoint(MeetingKind::Join))
        );
        assert_eq!(
            compare_same_width(a, c, SOURCE_CONFLICT, &mut 5_000),
            Err(PairRejection::UnprovenEndpoint(MeetingKind::Split))
        );
        let not_connected = [p(5., 2.), p(10., 2.)];
        assert_eq!(
            compare_same_width(a, lane(&not_connected, &not_connected), later, &mut 5_000),
            Err(PairRejection::UnprovenEndpoint(MeetingKind::Join))
        );
        assert!(compare_same_width(a, a, shared, &mut 5_000).is_err());
    }

    #[test]
    fn preserves_only_one_contained_existing_contact_without_centerline_events() {
        let a = [p(-8., 0.), p(8., 0.)];
        let old = [p(-6., 2.), p(0., 0.4), p(6., 2.)];
        let contained = [old[0], p(0., 0.6), old[2]];
        let expanded = [old[0], p(0., 0.2), old[2]];
        let detached = [old[0], p(0., 1.2), old[2]];
        let crossing = [p(-4., -4.), p(0.2, 4.), p(6., 4.)];
        let a = lane(&a, &a);
        let plain = PairTopology::default();
        let mut remaining = 30_000;
        assert!(
            compare_same_width(a, lane(&old, &contained), plain, &mut remaining)
                .unwrap()
                .is_empty()
        );
        let spent = 30_000 - remaining;
        assert_eq!(
            compare_same_width(a, lane(&old, &contained), plain, &mut (spent - 1)),
            Err(PairRejection::Geometry(Rejection::Budget))
        );
        assert!(
            compare_same_width(a, lane(&old, &old), plain, &mut 30_000)
                .unwrap()
                .is_empty()
        );
        assert!(
            compare_pair(a, lane(&old, &old), [1., 0.9], plain, &mut 30_000)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            compare_pair(a, lane(&old, &old), [1., 1.2], plain, &mut 30_000),
            Err(PairRejection::Geometry(Rejection::NewOverlap))
        );
        assert_eq!(
            proximity::pair(a, lane(&old, &contained), &mut 30_000),
            Err(Rejection::Unproven)
        );
        assert!(
            proximity::fixed_events(a, lane(&old, &contained), &mut 30_000)
                .unwrap()
                .is_empty()
        );

        for (source, published, expected) in [
            (&old, &expanded, Rejection::NewOverlap),
            (&detached, &old, Rejection::CreatedContact),
            (&old, &detached, Rejection::ChangedMeetings),
            (&old, &crossing, Rejection::ChangedMeetings),
        ] {
            assert_eq!(
                compare_same_width(a, lane(source, published), SOURCE_CONFLICT, &mut 30_000),
                Err(PairRejection::Geometry(expected))
            );
        }
        let twice = [p(-8., 3.), p(-5., 0.6), p(-1., 2.), p(4., 0.6), p(8., 3.)];
        assert_eq!(
            compare_same_width(a, lane(&old, &twice), plain, &mut 30_000),
            Err(PairRejection::Geometry(Rejection::Unproven))
        );
        let missing_end = PairTopology {
            shared_start: true,
            ..PairTopology::default()
        };
        assert_eq!(
            compare_same_width(a, lane(&old, &contained), missing_end, &mut 30_000),
            Err(PairRejection::UnprovenEndpoint(MeetingKind::Split))
        );
    }

    #[test]
    fn rejects_new_metric_contact_stations_inside_the_old_fractional_range() {
        let a = [p(-8., 0.), p(8., 0.)];
        let b = [p(-6., 2.), p(0., 0.4), p(6., 2.)];
        let longer = [
            b[0],
            p(-6., 7.),
            p(-4., 7.),
            p(-3., 2.),
            p(0., 0.6),
            p(3., 2.),
            p(4., 7.),
            p(6., 7.),
            b[2],
        ];
        let a = lane(&a, &a);
        let b = lane(&b, &longer);
        let projected = proximity::single_contact([a, b], &mut 30_000).unwrap();
        assert!(projected.meeting.is_none());
        for (old, new) in projected.source.into_iter().zip(projected.published) {
            assert!(old[0] < new[0] && new[1] < old[1]);
        }
        assert_eq!(
            compare_same_width(a, b, PairTopology::default(), &mut 30_000),
            Err(PairRejection::Geometry(Rejection::NewOverlap))
        );
    }

    #[test]
    fn unchanged_points_do_not_hide_wider_nominal_contact() {
        let a = [p(-8., 0.), p(0., 0.)];
        let crossing = [p(-3., -8.), p(-3., 8.)];
        let departure = [a[1], p(8., 0.)];
        let a = lane(&a, &a);
        let direct = PairTopology {
            a_then_b: true,
            ..PairTopology::default()
        };
        for (b, topology) in [
            (lane(&crossing, &crossing), SOURCE_CONFLICT),
            (lane(&departure, &departure), direct),
        ] {
            assert!(compare_pair(a, b, [1., 1.], topology, &mut 5_000).is_ok());
            assert!(compare_pair(a, b, [1., 0.5], topology, &mut 5_000).is_ok());
            assert_eq!(
                compare_pair(a, b, [1., 2.], topology, &mut 5_000),
                Err(PairRejection::Geometry(Rejection::NewOverlap))
            );
        }
    }
}
