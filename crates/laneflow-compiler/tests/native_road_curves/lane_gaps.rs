//! 从同一份编制来源独立读取车道路幅、具名支撑和方向许可。
use super::*;
use laneflow_static_contract::RoadCorridorOrdinal;
use laneflow_static_network::{BoundaryOwner as NetworkOwner, CorridorElement};

fn members() -> [BoundaryMemberInput; 2] {
    ["inner", "outer"].map(|key| {
        BoundaryMemberInput::AuthoringLane(
            AuthoringLaneReference::owner_scoped(vec!["part-0".into(), "section".into()], key)
                .unwrap(),
        )
    })
}

pub(super) fn source(
    width: f64,
    supports: &[(&str, [BoundaryStation; 2])],
    directions: u8,
) -> OwnedRoadEditingSourceBuffer {
    let [left, right] = members();
    let gap = LaneGapInput {
        left,
        right,
        width: LinearWidthProfile::try_new(width, width).unwrap(),
        support: supports
            .iter()
            .map(|&(key, [low, high])| GapSupportInput {
                local_key: key.into(),
                low,
                high,
            })
            .collect(),
    };
    save_gaps(vec![gap], directions)
}

fn save_gaps(gaps: Vec<LaneGapInput>, directions: u8) -> OwnedRoadEditingSourceBuffer {
    let [left, right] = members();
    let rule = BoundaryExtentInput {
        left,
        right,
        kind: BoundaryExtentKind::Rule,
        local_key: "cross".into(),
        low: BoundaryStation::CorridorEndpoint,
        high: BoundaryStation::CorridorEndpoint,
        payload: Some(BoundaryPayloadInput::CrossingRule {
            directions,
            effect: 1,
        }),
        canvas_selection: None,
    };
    save_lane_declarations(
        Program::try_new(p(0., 0., 0.), vec![Segment::line(p(0., 0., 60.))]).unwrap(),
        &[],
        (
            GeometryAccuracyProfile::Fine2Cm,
            GeometryDirectionProfile::Smooth1Deg,
        ),
        [RoadEditingLaneDirection::Forward; 2],
        CrossSectionCoverage::Complete,
        0,
        SectionFixture {
            lanes: [([3.2; 2], true); 2],
            extents: vec![rule],
            gaps,
            ..Default::default()
        },
    )
}

#[test]
fn physical_gap_support_and_direction_survive_publication_independently() {
    use BoundaryStation::{CorridorEndpoint as End, Fixed};
    for (width, directions, spans) in [
        (0.101, 3, vec![("paved", [End, End])]),
        (
            0.100,
            1,
            vec![("right", [Fixed(30.), End]), ("left", [End, Fixed(20.)])],
        ),
        (0.100, 3, vec![]),
    ] {
        let bytes = source(width, &spans, directions);
        let output = compile_saved(&bytes).unwrap();
        let published = publish(&output, "lane-gap");
        for spatial in [
            SpatialBuildOption::Omit,
            SpatialBuildOption::RetainAvailable,
        ] {
            let n = load_network(&published, spatial);
            let r = n.traffic().relations();
            let CorridorElement::RoadSection(section) = r
                .corridor_elements(RoadCorridorOrdinal::from_raw(0))
                .unwrap()[0]
            else {
                unreachable!()
            };
            let owner = NetworkOwner::Section(section);
            let (gap, support) = n.lane_gap(owner, 0).unwrap().unwrap();
            let w = (width * 1000.).round() as i32;
            assert_eq!(gap.widths_mm, [w as u32; 2]);
            assert_eq!(support.len(), spans.len());
            let lanes = gap.lanes;
            assert_eq!(
                n.station_mapping()
                    .lane_footprint(lanes[0])
                    .unwrap()
                    .ends_mm,
                [[1600, -1600]; 2]
            );
            assert_eq!(
                n.station_mapping()
                    .lane_footprint(lanes[1])
                    .unwrap()
                    .ends_mm,
                [[-1600 - w, -4800 - w]; 2]
            );
            let edges = lanes.map(|l| r.authoring_edge_chain(l).unwrap()[0]);
            for (order, bit) in [(edges, 1), ([edges[1], edges[0]], 2)] {
                let target = n
                    .handoff_targets(order[0], None)
                    .unwrap()
                    .find(|t| t.edges() == order)
                    .unwrap();
                let windows: Vec<_> = target.allowed_stations_mm().collect();
                assert_eq!(
                    windows.len(),
                    if directions & bit != 0 {
                        spans.len()
                    } else {
                        0
                    }
                );
                for range in windows {
                    assert!(
                        n.bind_route_handoff_window(n.network_revision(), target.window(range))
                            .is_ok()
                    );
                }
                if spans.len() != 1 {
                    assert!(
                        n.bind_route_handoff_window(
                            n.network_revision(),
                            target.window([19_000, 31_000])
                        )
                        .is_err()
                    );
                }
            }
        }
    }
}

#[test]
fn editing_source_and_stable_diffs_distinguish_width_support_and_rules() {
    use BoundaryStation::{CorridorEndpoint as End, Fixed};
    use laneflow_static_contract::PortableObjectKind;
    let bytes = source(0.101, &[("paved", [End, End])], 3);
    let section = RoadSectionReference::owner_scoped(vec!["part-0".into()], "section").unwrap();
    let decoded = LaneGapInput::read_from(
        RoadEditingModuleInput::try_new("native", bytes.as_bytes(), None).unwrap(),
        BoundaryOwner::Section(&section),
        &CompileProfile::single_network_10k_stable_entities(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(decoded.len(), 1);
    assert_eq!(
        decoded[0].width,
        LinearWidthProfile::try_new(0.101, 0.101).unwrap()
    );
    assert_eq!(decoded[0].support[0].local_key.as_ref(), "paved");
    assert_eq!(
        [decoded[0].support[0].low, decoded[0].support[0].high],
        [End, End]
    );
    let base = publish(&compile_saved(&bytes).unwrap(), "gap-diff");
    let rewritten = publish(
        &compile_saved(&save_gaps(decoded.into_vec(), 3)).unwrap(),
        "gap-diff",
    );
    assert_eq!(
        base.canonical_artifact().bytes(),
        rewritten.canonical_artifact().bytes()
    );
    let checked = laneflow_format::preflight_object_values(
        base.canonical_artifact().bytes(),
        PortableObjectKind::CanonicalArtifact,
        FormatLimits::HARD,
    )
    .unwrap();
    for (width, name, ends, dirs, expected) in [
        (0.101, "paved", [End, Fixed(22.)], 3, vec![(2, 13)]),
        (0.101, "renamed", [End, End], 3, vec![(0, 13), (1, 13)]),
        (0.100, "paved", [End, End], 3, vec![(2, 12)]),
        (0.101, "paved", [End, End], 1, vec![(2, 10)]),
    ] {
        let dest = source(width, &[(name, ends)], dirs);
        let target = emit_portable_candidate(
            &compile_saved(&dest).unwrap(),
            &PortableEmissionProvenance::try_new("gap-diff").unwrap(),
            FormatLimits::HARD,
            PortableDiffBase::Artifact(checked),
        )
        .unwrap();
        let bundle = super::handoff_binding::checked_bundle(&target);
        let changes = bundle
            .semantic_diff_view()
            .registry_view()
            .section(7)
            .unwrap()
            .table(0)
            .unwrap()
            .rows()
            .map(|row| {
                let byte = |tag| row.field_by_tag(tag).unwrap().value_bytes()[0];
                (byte(1), byte(2))
            })
            .filter(|(_, kind)| matches!(kind, 10 | 12 | 13))
            .collect::<Vec<_>>();
        assert_eq!(changes, expected);
    }
}

#[test]
fn malformed_gap_members_width_and_support_are_rejected_before_publication() {
    use BoundaryStation::{CorridorEndpoint as End, Fixed};
    use laneflow_road_editing_wire::generated::lane_flow::road_editing::v1 as wire;
    let good = source(
        0.100,
        &[("a", [End, Fixed(20.)]), ("b", [Fixed(30.), End])],
        3,
    );
    let raw = good.as_bytes();
    let parsed = wire::size_prefixed_root_as_road_editing_source(raw).unwrap();
    let gap = parsed
        .road_sections()
        .iter()
        .find(|s| !s.lane_gaps().is_empty())
        .unwrap()
        .lane_gaps()
        .get(0);
    let begin = |bytes: &[u8]| raw.subslice_range(bytes).unwrap().start;
    let width = begin(&gap.width().0);
    let second = gap.support().get(1);
    let low = begin(&second.low().0) + 8;
    let name = begin(second.local_key().as_bytes());
    let table = gap._tab;
    let pointer = |tag| table.loc() + usize::from(table.vtable().get(tag));
    let left = pointer(wire::LaneGap::VT_LEFT);
    let right = pointer(wire::LaneGap::VT_RIGHT);
    let target = |slot| slot + u32::from_le_bytes(raw[slot..slot + 4].try_into().unwrap()) as usize;
    let changes = [
        vec![(width, vec![0; 16])],
        vec![(low, 19.0f64.to_le_bytes().to_vec())],
        vec![(low, 20.0001f64.to_le_bytes().to_vec())],
        vec![(low, 65.0f64.to_le_bytes().to_vec())],
        vec![(name, b"a".to_vec())],
        vec![
            (left, ((target(right) - left) as u32).to_le_bytes().to_vec()),
            (
                right,
                ((target(left) - right) as u32).to_le_bytes().to_vec(),
            ),
        ],
    ];
    for edits in changes {
        let mut changed = raw.to_vec();
        for (at, value) in edits {
            changed[at..at + value.len()].copy_from_slice(&value);
        }
        let mut unit =
            CompilationUnitBuilder::new(CompileProfile::single_network_10k_stable_entities());
        if unit
            .add_road_editing_module(
                RoadEditingModuleInput::try_new("native", &changed, None).unwrap(),
            )
            .is_ok()
        {
            assert!(Compiler::new().compile(unit.build().unwrap()).is_err());
        }
    }
}

#[test]
fn rebind_rejects_a_withdrawn_support_or_shifted_edge() {
    use BoundaryStation::CorridorEndpoint as End;
    use laneflow_static_network::vehicle::{HandoffSourceEvidence, HandoffSourceModule};
    let base_source = source(0.100, &[("paved", [End, End])], 3);
    let bundle = publish(&compile_saved(&base_source).unwrap(), "rebind-gap");
    let base = load_network(&bundle, SpatialBuildOption::Omit);
    let verified = super::handoff_binding::checked_bundle(&bundle);
    let proof = |bytes| HandoffSourceModule {
        namespace: "city",
        document_key: "native",
        source_bytes: bytes,
    };
    let base_proof =
        HandoffSourceEvidence::check(&base, &verified, &[proof(base_source.as_bytes())]).unwrap();
    let r = base.traffic().relations();
    let CorridorElement::RoadSection(section) = r
        .corridor_elements(RoadCorridorOrdinal::from_raw(0))
        .unwrap()[0]
    else {
        unreachable!()
    };
    let lanes = r.section_lanes(section).unwrap();
    let edge = r.authoring_edge_chain(lanes[0]).unwrap()[0];
    let window = base
        .handoff_targets(edge, None)
        .unwrap()
        .next()
        .unwrap()
        .window([10_000, 30_000]);
    let bound = base
        .bind_route_handoff_window(base.network_revision(), window)
        .unwrap();
    assert_eq!(
        base.rebind_handoff_window(&base, bound, &base_proof, &base_proof)
            .unwrap(),
        bound
    );
    for dest in [
        source(0.100, &[], 3),
        source(0.100, &[("paved", [End, BoundaryStation::Fixed(22.)])], 3),
        source(0.101, &[("paved", [End, End])], 3),
    ] {
        let target = publish(&compile_saved(&dest).unwrap(), "rebind-gap");
        let n = load_network(&target, SpatialBuildOption::Omit);
        let verified = super::handoff_binding::checked_bundle(&target);
        let target_proof = HandoffSourceEvidence::check(
            &n,
            &verified,
            &[HandoffSourceModule {
                namespace: "city",
                document_key: "native",
                source_bytes: dest.as_bytes(),
            }],
        )
        .unwrap();
        assert!(
            n.rebind_handoff_window(&base, bound, &base_proof, &target_proof)
                .is_err()
        );
    }
}
