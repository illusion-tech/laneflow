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
    fn a_detour_outside_the_contact_does_not_widen_it() {
        // `b` 在接触之外绕远 5 m，里程变长；接触本身变浅，没有外扩。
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
        assert!(
            compare_same_width(a, lane(&b, &longer), PairTopology::default(), &mut 30_000)
                .unwrap()
                .is_empty()
        );
    }

    /// 上游有一个折点的车道：从 (-6, 12) 直行到 (-6, 2)，折向 (0, 0.4)，再到 (6, 2)。
    /// 发布时只把这个折点倒圆，回切 2 m；之后的两条弦与来源重合。
    fn lane_with_a_rounded_upstream_corner() -> ([[f64; 3]; 4], Vec<[f64; 3]>) {
        let source = [p(-6., 12.), p(-6., 2.), p(0., 0.4), p(6., 2.)];
        let cutback = 2.;
        let leg = (6_f64 * 6. + 1.6 * 1.6).sqrt();
        let out = [6. / leg, -1.6 / leg];
        let turn = libm::acos(-out[1]);
        let radius = cutback / libm::tan(turn * 0.5);
        let center = [-6. + radius, 2. + cutback];
        let mut published = vec![source[0], p(-6., 2. + cutback)];
        published.extend((1..4).map(|k| {
            let angle = std::f64::consts::PI + turn * f64::from(k) / 4.;
            p(
                center[0] + radius * libm::cos(angle),
                center[1] + radius * libm::sin(angle),
            )
        }));
        published.push(p(-6. + cutback * out[0], 2. + cutback * out[1]));
        published.extend([source[2], source[3]]);
        (source, published)
    }

    #[test]
    fn rounding_an_upstream_corner_does_not_widen_the_contact() {
        let a = [p(-8., 0.), p(8., 0.)];
        let a = lane(&a, &a);
        let (source, published) = lane_with_a_rounded_upstream_corner();
        let b = lane(&source, &published);
        // 倒圆让车道在接触之前变短约 0.6 m，接触的里程提前，位置不变。
        let projected = proximity::single_contact([a, b], &mut 60_000).unwrap();
        assert!(projected.published[1][0] < projected.source[1][0]);
        for (width, verdict) in [
            (0.9, Ok(())),
            (1., Ok(())),
            // 路幅加宽 0.2 m，同一份点列的重叠加深 0.1 m。
            (1.2, Err(PairRejection::Geometry(Rejection::NewOverlap))),
        ] {
            assert_eq!(
                compare_pair(a, b, [1., width], PairTopology::default(), &mut 60_000)
                    .map(|meetings| assert!(meetings.is_empty())),
                verdict,
                "{width}"
            );
        }
        // 倒圆之后的折点向对侧移近 0.2 m。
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

    /// 两条等宽 3.2 m 的车道，按各自的来源和发布点列比较既有的路幅接触。交换两条车道，
    /// 结论须相同。
    fn compare_contact(
        [a_source, a_published]: [&[[f64; 3]]; 2],
        [b_source, b_published]: [&[[f64; 3]]; 2],
    ) -> Result<(), PairRejection> {
        let wide = |source, published| Lane {
            width_m: 3.2,
            ..lane(source, published)
        };
        let a = wide(a_source, a_published);
        let b = wide(b_source, b_published);
        let [verdict, swapped] = [[a, b], [b, a]].map(|[a, b]| {
            let topology = PairTopology::default();
            compare_pair(a, b, [3.2, 3.2], topology, &mut 200_000)
                .map(|meetings| assert!(meetings.is_empty()))
        });
        assert_eq!(verdict, swapped);
        verdict
    }

    const WIDER: Result<(), PairRejection> = Err(PairRejection::Geometry(Rejection::NewOverlap));

    /// 把 `(x, z)` 点列移到离原点 `at` 米处，并舍入到发布用的 `f32`。
    fn placed(points: &[[f64; 2]], at: f64, rounded: bool) -> Vec<[f64; 3]> {
        let round = |v: f64| if rounded { f64::from(v as f32) } else { v };
        points
            .iter()
            .map(|[x, z]| p(round(x + at), round(z + at)))
            .collect()
    }

    #[test]
    fn an_existing_contact_may_deepen_by_at_most_ten_millimetres() {
        // 全长接触、相距 3 m 的两条直车道，来源重叠 200 mm。`b` 整体或只在中间移动。
        let a = [[0., 0.], [60., 0.]];
        let b = [[0., 3.], [60., 3.]];
        for at in [0., 6_000., 8_192.] {
            let source = [placed(&a, at, false), placed(&b, at, false)];
            let published = placed(&a, at, true);
            for (closer, verdict) in [(-0.1, Ok(())), (0.008, Ok(())), (0.012, WIDER), (2., WIDER)]
            {
                let whole = [[0., 3. - closer], [60., 3. - closer]];
                let middle = [b[0], [30., 3. - closer], b[1]];
                for moved in [&whole[..], &middle] {
                    assert_eq!(
                        compare_contact(
                            [&source[0], &published],
                            [&source[1], &placed(moved, at, true)]
                        ),
                        verdict,
                        "{at} {closer} {}",
                        moved.len()
                    );
                }
            }
        }
    }

    #[test]
    fn deepening_by_exactly_the_tolerance_does_not_depend_on_extra_knots() {
        // 全长接触，`b` 的中段由 3.01 m 移到 3 m 附近。3 m 时恰好加深 10 mm。
        let a = [p(0., 0.), p(60., 0.)];
        let line = |middle: f64| {
            let z = [3.125, 3.125, middle, middle, 3.125, 3.125];
            [0., 10., 20., 40., 50., 60.]
                .into_iter()
                .zip(z)
                .map(|(x, z)| p(x, z))
                .collect::<Vec<_>>()
        };
        let source = line(3.01);
        for (middle, verdict) in [
            (3_f32.next_up(), Ok(())),
            (3., Ok(())),
            (3_f32.next_down(), WIDER),
        ] {
            let published = line(middle.into());
            let mut with_knot = published.clone();
            with_knot.insert(3, p(30., middle.into()));
            for published in [published, with_knot] {
                assert_eq!(
                    compare_contact([&a, &a], [&source, &published]),
                    verdict,
                    "{middle:?} {}",
                    published.len()
                );
            }
        }
    }

    #[test]
    fn deepening_short_of_the_deepest_overlap_is_not_compared() {
        // 两版都全长接触，最深重叠都是 1.45 m。发布后 x = 36 到 52 一段加深 500 mm，没有超过
        // 最深处。
        let a = [p(0., 0.), p(70., 0.)];
        let x = [0., 2., 18., 20., 36., 52., 68., 70.];
        let line = |z: [f64; 8]| std::array::from_fn::<_, 8, _>(|i| p(x[i], z[i]));
        let source = line([1.75, 1.75, 2.25, 2.25, 2.25, 2.25, 2.25, 2.25]);
        let published = line([1.75, 1.75, 2.25, 2.25, 1.75, 1.75, 2.25, 2.25]);
        assert_eq!(compare_contact([&a, &a], [&source, &published]), Ok(()));
    }

    #[test]
    fn a_contact_may_extend_along_the_lane_by_at_most_ten_millimetres() {
        // `b` 在 x = 20 到 40 之间与 `a` 重叠 200 mm，两侧以 1:2 的坡度离开。发布时一侧或两侧
        // 的坡向外平移 `shift`，最深处不变。
        let a = [[0., 0.], [60., 0.]];
        let line = |start: f64, end: f64| {
            [
                [0., 3.5],
                [19. - start, 3.5],
                [20. - start, 3.],
                [40. + end, 3.],
                [41. + end, 3.5],
                [60., 3.5],
            ]
        };
        for at in [0., 6_000., 8_000.] {
            let a_source = placed(&a, at, false);
            let b_source = placed(&line(0., 0.), at, false);
            let a_published = placed(&a, at, true);
            for (shift, verdict) in [(-0.02, Ok(())), (0.008, Ok(())), (0.018, WIDER)] {
                for moved in [line(shift, 0.), line(0., shift), line(shift, shift)] {
                    assert_eq!(
                        compare_contact(
                            [&a_source, &a_published],
                            [&b_source, &placed(&moved, at, true)]
                        ),
                        verdict,
                        "{at} {shift} {moved:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_shallow_overlap_may_not_extend_over_a_lane_that_was_apart() {
        // `b` 在 x = 20 到 40 之间与 `a` 重叠 200 mm，两侧各退到路幅相距 0.5 mm，来源在那里
        // 没有接触。发布时一侧或两侧的 10 m 移近到重叠 `depth`。不超过坐标舍入的重叠不计。
        let a = [[0., 0.], [60., 0.]];
        let apart = 3.2005;
        let line = |start: f64, end: f64| {
            [
                [0., start],
                [10., start],
                [20., 3.],
                [40., 3.],
                [50., end],
                [60., end],
            ]
        };
        for at in [0., 6_000., 8_000.] {
            let a_source = placed(&a, at, false);
            let b_source = placed(&line(apart, apart), at, false);
            let a_published = placed(&a, at, true);
            for (depth, verdict) in [
                (-0.005, Ok(())),
                (0., Ok(())),
                (0.003, WIDER),
                (0.008, WIDER),
            ] {
                let near = 3.2 - depth;
                for moved in [line(near, apart), line(apart, near), line(near, near)] {
                    assert_eq!(
                        compare_contact(
                            [&a_source, &a_published],
                            [&b_source, &placed(&moved, at, true)]
                        ),
                        verdict,
                        "{at} {depth} {moved:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_contact_broken_into_parts_stays_inside_the_source_contact() {
        // 来源只在前半程重叠 20 mm。
        let a = [p(0., 0.), p(60., 0.)];
        let source = [p(0., 3.18), p(20., 3.18), p(24., 3.21), p(60., 3.21)];
        // 发布后 x = 10 处只重叠 0.5 mm，其余不变。
        let split = [
            source[0],
            p(8., 3.18),
            p(10., 3.1995),
            p(12., 3.18),
            source[1],
            source[2],
            source[3],
        ];
        assert_eq!(compare_contact([&a, &a], [&source, &split]), Ok(()));
        // 发布后前半程不变，后半程另有一段重叠 15 mm。
        let again = [
            source[0],
            source[1],
            p(24., 3.1995),
            p(40., 3.1995),
            p(50., 3.185),
            p(60., 3.1995),
        ];
        assert_eq!(compare_contact([&a, &a], [&source, &again]), WIDER);
    }

    #[test]
    fn a_sliver_split_off_by_rounding_is_not_a_second_contact() {
        const UNPROVEN: Result<(), PairRejection> =
            Err(PairRejection::Geometry(Rejection::Unproven));
        // 来源 `b` 全长接触，末端只重叠 0.04 mm。发布点列由来源舍入到 f32，或先在直线上加一个
        // 切点再舍入。切点处两条车道分离 0.14 mm，它后面的一段自成一个接触域，只重叠 0.14 mm。
        let a = [p(0., 5_000.), p(50., 5_000.25)];
        let source = [p(0., 5_003.19), p(40., 5_003.4)];
        let start = p(0., 5_003.189_941_406_25);
        let knot = p(39.75, 5_003.398_925_781_25);
        // 车道反向后，浅接触域先于主接触域出现。
        let reversed = |points: &[[f64; 3]]| -> Vec<_> {
            points.iter().rev().map(|q| p(50. - q[0], q[2])).collect()
        };
        let rounded = [start, p(40., 5_003.399_902_343_75)];
        assert_eq!(compare_contact([&a, &a], [&source, &rounded]), Ok(()));
        for (end, verdict) in [
            (5_003.399_902_343_75, Ok(())),
            (5_003.399_414_062_5, Ok(())),
            // 末段重叠 1.1 mm。
            (5_003.398_925_781_25, UNPROVEN),
        ] {
            let end = p(40., end);
            let with_knot = [start, knot, end];
            assert_eq!(
                compare_contact([&a, &a], [&source, &with_knot]),
                verdict,
                "{end:?}"
            );
            let [a, source, with_knot] = [&a[..], &source, &with_knot].map(reversed);
            assert_eq!(
                compare_contact([&a, &a], [&source, &with_knot]),
                verdict,
                "{end:?}"
            );
        }
    }

    #[test]
    fn a_shallow_contact_is_only_ignored_beside_an_existing_contact() {
        // `b` 在 x = 50 处下探到与 `a` 重叠 `depth`，来源在那里相距 10 mm。
        let a = [p(0., 0.), p(60., 0.)];
        let dip = |head: [[f64; 3]; 3], depth: f64| {
            let tail = [p(40., 3.21), p(50., 3.2 - depth), p(60., 3.21)];
            [&head[..], &tail].concat()
        };
        // 来源另有一段既有接触时，不超过 1 mm 的一段不计。
        let contact = [p(0., 3.18), p(20., 3.18), p(24., 3.21)];
        for (depth, verdict) in [
            (0.0005, Ok(())),
            (0.0015, Err(PairRejection::Geometry(Rejection::Unproven))),
        ] {
            let source = dip(contact, -0.01);
            let published = dip(contact, depth);
            assert_eq!(
                compare_contact([&a, &a], [&source, &published]),
                verdict,
                "{depth}"
            );
        }
        // 来源没有接触，或者只有中心线交叉时，同样深的一段仍按原规则拒绝。
        let apart = [p(0., 3.21), p(20., 3.21), p(24., 3.21)];
        let another = [p(0., 3.21), p(20., 3.1995), p(24., 3.21)];
        let crossing = [p(0., -10.), p(10., 10.), p(24., 10.)];
        for ([source, published], rejection) in [
            ([apart, apart], Rejection::CreatedContact),
            ([apart, another], Rejection::Unproven),
            ([crossing, crossing], Rejection::Unproven),
        ] {
            let source = dip(source, -0.01);
            let published = dip(published, 0.0005);
            assert_eq!(
                compare_contact([&a, &a], [&source, &published]),
                Err(PairRejection::Geometry(rejection)),
                "{rejection:?}"
            );
        }
    }

    #[test]
    fn a_source_that_doubles_back_does_not_hide_a_new_overlap() {
        // 来源 `b` 在 x = 0 附近折返，发布改成直线。直线上 x = 0.25 处重叠 20 mm，来源在最近的
        // 一处相距 94 mm；重叠区间的两端却都对应到来源的接触里。
        let a = [p(-18., 0.), p(14., 0.)];
        let source = [
            p(-18., 3.75),
            p(-10., 3.5),
            p(-0.1, 3.65),
            p(0.1, 3.45),
            p(-0.1, 3.05),
            p(0.15, 2.8),
            p(6., 3.),
            p(14., 2.75),
        ];
        let straight = [source[0], source[1], source[6], source[7]];
        assert_eq!(
            compare_contact([&a, &a], [&source, &straight]),
            Err(PairRejection::Geometry(Rejection::Unproven))
        );
        let with_knot = [
            source[0],
            source[1],
            p(0.25, 3.179_687_5),
            source[6],
            source[7],
        ];
        assert_eq!(compare_contact([&a, &a], [&source, &with_knot]), WIDER);
    }

    #[test]
    fn densely_sampled_lanes_fit_the_readback_budget() {
        // 250 m 长的两条车道每 0.25 m 一个折点，发布点列只把来源舍入到 f32。`b` 全长接触，
        // 或在最后 50 m 离开 `a`。
        let line = |z: &dyn Fn(f64) -> f64| {
            (0..=1_000)
                .map(|i| p(f64::from(i) / 4., z(f64::from(i) / 4.)))
                .collect::<Vec<_>>()
        };
        let a = line(&|_| 0.);
        for leave in [0., 0.021] {
            let b = |x: f64| 3.01 + leave * (x - 200.).max(0.);
            let source = line(&b);
            let published = line(&|x| f64::from(b(x) as f32));
            let wide = |source, published| Lane {
                width_m: 3.2,
                ..lane(source, published)
            };
            let mut work = super::super::WORK_LIMIT;
            let meetings = compare_pair(
                wide(&a, &a),
                wide(&source, &published),
                [3.2, 3.2],
                PairTopology::default(),
                &mut work,
            );
            assert_eq!(meetings, Ok(Vec::new()), "{leave}");
        }
    }

    #[test]
    fn rounding_published_coordinates_does_not_widen_a_contact() {
        // 发布点列是来源点列舍入到 f32，或先在每条弦上加一个切点再舍入。7 km 处各坐标的
        // 误差可达 0.24 mm。`b` 全长接触，或在中途离开 `a`。
        for k in 0..200 {
            let [east, north] = [
                7_000.013 + 0.037 * f64::from(k),
                5_000.029 + 0.053 * f64::from(k),
            ];
            let line = |side: f64, leave: f64| {
                [
                    [0., 0.],
                    [17.31, 0.4],
                    [30.77, 2.9],
                    [41.13, 2.1],
                    [60.59, 7.3 + leave],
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
            for leave in [0., 0.6, 3.] {
                let [a, b] = [line(0., 0.), line(3., leave)];
                for cuts in [&[0.][..], &[0., 0.37]] {
                    let [a_published, b_published] = [&a, &b].map(|points| rounded(points, cuts));
                    assert_eq!(
                        compare_contact([&a, &a_published], [&b, &b_published]),
                        Ok(()),
                        "{k} {leave} {cuts:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_knot_on_the_source_line_does_not_change_the_contact_verdict() {
        // `b` 逐渐离开 `a`，接触在中途结束。发布只在同一条直线上多一个点。
        let a = [p(6_000., 0.), p(6_010., 0.), p(6_020., 0.)];
        let b = [p(6_000., 3.), p(6_020., 3.5)];
        for x in [6_005., 6_010., 6_016.] {
            let knot = p(x, 3. + (x - 6_000.) / 40.);
            assert_eq!(
                compare_contact([&a, &a], [&b, &[b[0], knot, b[1]]]),
                Ok(()),
                "{x}"
            );
        }
    }

    #[test]
    fn a_contact_is_judged_by_depth_and_not_by_chainage() {
        // `b` 的里程终点越过来源 1 mm，位置没有越出；两条车道在接触里面靠近，重叠加深 34 mm。
        let side = 205. / 16_384.;
        let a = [p(-2., 0.), p(8., 0.)];
        let a_published = [
            a[0],
            p(-1., -1. / 32.),
            p(1., -1. / 32.),
            p(4., -side),
            p(7., -side),
            a[1],
        ];
        let b = [p(0., 3.1875), p(6., 3.1875)];
        let b_published = [b[0], p(1.5, 3.140_625), p(4.5, 3.140_625), b[1]];
        assert_eq!(
            compare_contact([&a, &a_published], [&b, &b_published]),
            WIDER
        );
        // 斜向直线的中点移动不到 1 mm，里程增加 0.003 mm。在原点和 8.2 km 处结论相同。
        for at in [0., 8_200.] {
            let a = [-6., 6.].map(|t| p(at + t + 2.125, at + t - 2.125));
            let b = [-6., 6.].map(|t| p(at + t, at + t));
            let near = [-0.125, 0.125].map(|t| p(at + t, at + t));
            let moved = p(at, at + 1. / 1_024.);
            let b_published = [b[0], near[0], moved, near[1], b[1]];
            assert_eq!(
                compare_contact([&a, &a], [&b, &b_published]),
                Ok(()),
                "{at}"
            );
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
