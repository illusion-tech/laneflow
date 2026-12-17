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

    /// 上游有一个折点的车道：从 (-6, 12) 直行到 (-6, 2)，折向 (0, 0.4)，再到 (6, 2)。
    /// 发布时只把这个折点倒圆，回切 2 m；之后的两条弦与来源重合。
    fn lane_with_a_rounded_upstream_corner() -> ([[f64; 3]; 4], Vec<[f64; 3]>) {
        let source = [p(-6., 12.), p(-6., 2.), p(0., 0.4), p(6., 2.)];
        let cutback = 2.;
        let leg = (6_f64.powi(2) + 1.6_f64.powi(2)).sqrt();
        let out = [6. / leg, -1.6 / leg];
        let turn = (-out[1]).acos();
        let radius = cutback / (turn * 0.5).tan();
        let center = [-6. + radius, 2. + cutback];
        let mut published = vec![source[0], p(-6., 2. + cutback)];
        published.extend((1..4).map(|k| {
            let angle = std::f64::consts::PI + turn * f64::from(k) / 4.;
            p(
                center[0] + radius * angle.cos(),
                center[1] + radius * angle.sin(),
            )
        }));
        published.push(p(-6. + cutback * out[0], 2. + cutback * out[1]));
        published.extend([source[2], source[3]]);
        (source, published)
    }

    #[test]
    fn contact_after_a_rounded_corner_is_compared_between_the_common_points() {
        let a = [p(-8., 0.), p(8., 0.)];
        let a = lane(&a, &a);
        let (source, published) = lane_with_a_rounded_upstream_corner();
        let b = lane(&source, &published);
        // 倒圆让车道在接触之前变短约 0.6 m。按整条车道换算时，发布的接触起点在比例上
        // 和米数上都早于来源的接触起点。
        let length = |points: &[[f64; 3]]| {
            points
                .windows(2)
                .map(|w| (w[1][0] - w[0][0]).hypot(w[1][2] - w[0][2]))
                .sum::<f64>()
        };
        assert!(length(&source) - length(&published) > 0.5);
        let projected = proximity::single_contact([a, b], &mut 60_000).unwrap();
        let [old, new] = [projected.source[1], projected.published[1]];
        assert!(new[0] < old[0] && new[0] * length(&published) < old[0] * length(&source));
        // 接触落在与来源重合的两条弦上。路幅收窄后接触区间在这两条弦上缩小，
        // 在相邻共同点之间换算后落在来源的接触区间内。
        assert!(
            compare_pair(a, b, [1., 0.9], PairTopology::default(), &mut 60_000)
                .unwrap()
                .is_empty()
        );
        // 同一份点列，路幅加宽后接触区间在这两条弦上扩大。
        assert_eq!(
            compare_pair(a, b, [1., 1.2], PairTopology::default(), &mut 60_000),
            Err(PairRejection::Geometry(Rejection::NewOverlap))
        );
        // 倒圆之后的折点向对侧移近 0.2 m：这个折点不再是共同点，接触区间实际扩大。
        let mut closer = published.clone();
        let knot = closer.len() - 2;
        closer[knot] = p(0., 0.2);
        assert_eq!(
            compare_pair(
                a,
                lane(&source, &closer),
                [1., 1.],
                PairTopology::default(),
                &mut 60_000
            ),
            Err(PairRejection::Geometry(Rejection::NewOverlap))
        );
    }

    /// 两条等宽 3.2 m 的车道，按各自的来源和发布点列比较既有的路幅接触。
    fn compare_contact(
        [a_source, a_published]: [&[[f64; 3]]; 2],
        [b_source, b_published]: [&[[f64; 3]]; 2],
    ) -> Result<(), PairRejection> {
        let wide = |source, published| Lane {
            width_m: 3.2,
            ..lane(source, published)
        };
        compare_pair(
            wide(a_source, a_published),
            wide(b_source, b_published),
            [3.2, 3.2],
            PairTopology::default(),
            &mut 60_000,
        )
        .map(|meetings| assert!(meetings.is_empty()))
    }

    #[test]
    fn a_contact_over_whole_lanes_may_not_grow_after_the_last_common_point() {
        // 两条车道全长相互接触，发布后仍是全长。`b` 在最后一个共同点之后绕远 40 mm，
        // 接触区间两端的比例都没有变。
        let a = [p(0., 0.), p(10., 0.), p(60., 0.)];
        let b = [p(0., 3.), p(10., 3.), p(60., 3.)];
        let detour = [b[0], b[1], p(35., 2.), b[2]];
        assert_eq!(
            compare_contact([&a, &a], [&b, &detour]),
            Err(PairRejection::Geometry(Rejection::NewOverlap))
        );
        // 反过来由绕远变直时接触变短。
        assert_eq!(compare_contact([&a, &a], [&detour, &b]), Ok(()));
    }

    #[test]
    fn a_contact_may_not_grow_between_the_common_points_inside_it() {
        // 接触从第一条斜弦上开始，到最后一条斜弦上结束。发布后两端各向内移约 0.1 mm，
        // 中间绕远约 40 mm：两端各自在相邻共同点之间换算后都在来源的接触区间内，
        // 接触本身变长约 24 mm。
        let a = [p(-20., 0.), p(0., 0.), p(50., 0.), p(70., 0.)];
        let b = [
            p(-20., 4.),
            p(-10., 3.5),
            p(0., 3.),
            p(50., 3.),
            p(60., 3.5),
            p(70., 4.),
        ];
        let quantized = |x: f64, z: f64| p(f64::from(x as f32), f64::from(z as f32));
        let knots = |middle: Option<[f64; 3]>| {
            let mut points = vec![b[0], quantized(-10., 3.501), b[2]];
            points.extend(middle);
            points.extend([b[3], quantized(60., 3.501), b[5]]);
            points
        };
        assert_eq!(
            compare_contact([&a, &a], [&b, &knots(Some(p(25., 2.)))]),
            Err(PairRejection::Geometry(Rejection::NewOverlap))
        );
        // 中间不绕远时，同样移动的两端使接触变短。
        assert_eq!(compare_contact([&a, &a], [&b, &knots(None)]), Ok(()));
    }

    #[test]
    fn contact_growth_is_judged_alike_wherever_the_network_lies() {
        // 全部坐标都能用 f32 精确表示，没有舍入误差。前两个算例全长相互接触。6 km 处 f32 的
        // 末位是 0.49 mm。每个算例是 `a` 的点列，以及 `b` 的来源和发布点列；发布点列在每条
        // 弦的中点多加一个折点时，形状和结论都不变。
        let flat = |z: f64| vec![[0., z], [1., z], [13., z], [14., z]];
        let mut bulged = flat(3.);
        bulged.splice(2..2, [[4., 3.046_875], [10., 2.953_125]]);
        // 弯道的中间 29 个折点各移动 1.2 mm，只改变 z；弧长增加 1.008 mm。
        let bend = |side: f64, shift: f64| -> Vec<_> {
            (0..=32)
                .map(|i| {
                    let z = f64::from((i - 16) * (i - 16)) / 32. + side;
                    let moved = (2..=30).contains(&i);
                    [f64::from(2 * i), if moved { z - shift } else { z }]
                })
                .collect()
        };
        let cases = [
            // 直道中间插入两个点，弧长增加 1.465 mm。
            (flat(0.), flat(3.), bulged),
            (bend(0., 0.), bend(3., 0.), bend(3., 5. / 4096.)),
            // 接触在最后一条弦上结束。这条弦的起点后移 1.95 mm，接触变长 1.17 mm。
            (
                vec![[0., 0.], [10., 0.], [20., 0.]],
                vec![[0., 3.], [10. - 2. / 1024., 3.], [20., 3.5]],
                vec![[0., 3.], [10., 3.], [20., 3.5]],
            ),
        ];
        let halved = |points: &[[f64; 3]]| -> Vec<_> {
            let middles = points
                .windows(2)
                .flat_map(|w| [w[0], std::array::from_fn(|i| (w[0][i] + w[1][i]) / 2.)]);
            middles.chain(points.last().copied()).collect()
        };
        for (case, (a, source, longer)) in cases.iter().enumerate() {
            for east in [0., 6_000., 12_000.] {
                let at = |points: &[[f64; 2]]| -> Vec<_> {
                    points.iter().map(|[x, z]| p(x + east, *z)).collect()
                };
                let [a, b, longer] = [a, source, longer].map(|points| at(points));
                for (source, published, verdict) in [
                    (
                        &b,
                        &longer,
                        Err(PairRejection::Geometry(Rejection::NewOverlap)),
                    ),
                    (&longer, &b, Ok(())),
                ] {
                    for published in [published.clone(), halved(published)] {
                        assert!(
                            published
                                .iter()
                                .flatten()
                                .all(|v| f64::from(*v as f32) == *v)
                        );
                        assert_eq!(
                            compare_contact([&a, &a], [source, &published]),
                            verdict,
                            "{case} {east} {}",
                            published.len()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn rounding_published_coordinates_is_not_contact_growth() {
        // 两条全长接触的车道，发布点列是来源点列舍入到 f32，或先在每条弦上加一个切点再舍入。
        // 12 km 处各坐标的误差可达 0.49 mm，弧长随之增减，接触没有变化。
        let mut longer = 0;
        for k in 0..200 {
            let [east, north] = [
                12_000.013 + 0.037 * f64::from(k),
                9_000.029 + 0.053 * f64::from(k),
            ];
            let line = |side: f64| {
                [
                    [0., 0.],
                    [17.31, 0.4],
                    [30.77, 2.9],
                    [41.13, 2.1],
                    [60.59, 7.3],
                ]
                .map(|[x, z]| p(x + east, z + north + side))
            };
            let rounded = |points: &[[f64; 3]], cuts: &[f64]| -> Vec<_> {
                let cuts = points.windows(2).flat_map(|w| {
                    let cut = |t: &f64| std::array::from_fn(|i| w[0][i] + t * (w[1][i] - w[0][i]));
                    cuts.iter().map(cut)
                });
                cuts.chain(points.last().copied())
                    .map(|q: [f64; 3]| q.map(|v| f64::from(v as f32)))
                    .collect()
            };
            let length = |points: &[[f64; 3]]| {
                points
                    .windows(2)
                    .map(|w| (w[1][0] - w[0][0]).hypot(w[1][2] - w[0][2]))
                    .sum::<f64>()
            };
            let [a, b] = [line(0.), line(3.)];
            for cuts in [&[0.][..], &[0., 0.37]] {
                let [a_published, b_published] = [&a, &b].map(|points| rounded(points, cuts));
                longer += usize::from(length(&b_published) > length(&b) + 1e-4);
                assert_eq!(
                    compare_contact([&a, &a_published], [&b, &b_published]),
                    Ok(()),
                    "{k} {cuts:?}"
                );
            }
        }
        assert!(longer > 40, "{longer}");
    }

    #[test]
    fn a_collinear_knot_does_not_change_the_contact_verdict() {
        // 直线车道全长接触，来源两端不在 f32 上。舍入使它变长 0.46875 mm。
        let a = [p(6_000., 0.), p(6_007., 0.), p(6_014., 0.)];
        let b = [p(6_000.01, 3.), p(6_013.99, 3.)];
        let step = 2.0_f64.powi(-11);
        let rounded = [p(6_000.009_765_625, 3.), p(6_013.990_234_375, 3.)];
        for (ulps, verdict) in [
            (0., Ok(())),
            // 再各伸长一个或两个末位，来源端点就不可能舍入到这里。
            (1., Err(PairRejection::Geometry(Rejection::NewOverlap))),
            (2., Err(PairRejection::Geometry(Rejection::NewOverlap))),
        ] {
            let [start, end] = [
                p(rounded[0][0] - ulps * step, 3.),
                p(rounded[1][0] + ulps * step, 3.),
            ];
            for published in [vec![start, end], vec![start, p(6_007., 3.), end]] {
                assert!(
                    published
                        .iter()
                        .flatten()
                        .all(|v| f64::from(*v as f32) == *v)
                );
                assert_eq!(
                    compare_contact([&a, &a], [&b, &published]),
                    verdict,
                    "{ulps} {published:?}"
                );
            }
        }
    }

    #[test]
    fn a_rounded_lane_end_stays_where_the_source_lane_ends() {
        // `b` 从起点起逐渐离开 `a`，接触在中途结束。起点舍入后前移 0.23 mm，接触终点的站位
        // 随之增加，终点本身没有后移。
        let a = [p(6_000., 0.), p(6_010., 0.), p(6_020., 0.)];
        let b = [p(6_000.01, 3.), p(6_020., 3.5)];
        for (ulps, verdict) in [
            (0., Ok(())),
            // 再前移两个末位，来源起点就不可能舍入到这里。
            (2., Err(PairRejection::Geometry(Rejection::NewOverlap))),
        ] {
            let start = p(6_000.009_765_625 - ulps * 2.0_f64.powi(-11), 3.);
            let middle = p((start[0] + 6_020.) / 2., 3.25);
            for published in [vec![start, b[1]], vec![start, middle, b[1]]] {
                assert!(
                    published
                        .iter()
                        .flatten()
                        .all(|v| f64::from(*v as f32) == *v)
                );
                assert_eq!(
                    compare_contact([&a, &a], [&b, &published]),
                    verdict,
                    "{ulps} {published:?}"
                );
            }
        }
    }

    #[test]
    fn rounding_is_bounded_on_each_side_of_a_power_of_two() {
        // f32 在 8192 以下的末位是以上的一半。来源折点是紧邻 8192 的另一个 f32，不会舍入到
        // 8192；它移到 8192 使弧长增加 0.015 mm。
        for (side, z) in [(1., 0.), (1., 8_192.), (-1., 0.), (-1., -8_192.)] {
            let line = |offsets: [f64; 5]| -> Vec<_> {
                (0..5)
                    .map(|i| p(f64::from(4 * i as i32), z - side * offsets[i]))
                    .collect()
            };
            let a = line([3.; 5]);
            let [source, longer] =
                [1. / 2_048., 0.].map(|apex| line([1. / 8., 1. / 16., apex, 1. / 16., 1. / 8.]));
            assert!(
                [&source, &longer]
                    .into_iter()
                    .flatten()
                    .flatten()
                    .all(|v| f64::from(*v as f32) == *v)
            );
            assert_eq!(
                compare_contact([&a, &a], [&source, &longer]),
                Err(PairRejection::Geometry(Rejection::NewOverlap)),
                "{z}"
            );
            assert_eq!(compare_contact([&a, &a], [&longer, &source]), Ok(()), "{z}");
        }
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
