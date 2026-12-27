use super::*;
use laneflow_compiler::{GateInterpretation, GateProhibition, RegulationIdentity};
use laneflow_runtime::{TrafficWorld, deterministic_state_digest};
use laneflow_static_contract::{EntityKind, LaneEdgeOrdinal, SignalAspect};
use laneflow_static_network::{SharedNetworkRevision, vehicle::HandoffLaneSide};

#[derive(Clone, Copy)]
pub(super) enum SourceStop {
    OnOccurrence,
    OnContinuation,
    Upstream,
    Both,
    WithTurn,
    ParallelFork,
    TargetSignal(&'static [(&'static str, SignalAspect, u64)]),
    TargetConflict,
    /// 目标车道在 `stop_m` 处分成直行与转弯两条路径。两条参与流的冲突段都从 Gate 开始，在停止线后
    /// `clear_m` 处结束。
    TargetFork {
        stop_m: f64,
        clear_m: f64,
    },
}

impl SourceStop {
    pub(super) fn add_to(self, builder: &mut RoadEditingSourceModuleBuilder) {
        use RoadEditingDeclaration as D;
        let (entry, exit) = match self {
            Self::OnOccurrence | Self::Both => ("s2", "s3"),
            Self::OnContinuation => ("s3", "s4"),
            Self::Upstream | Self::WithTurn | Self::ParallelFork => ("s1", "s2"),
            Self::TargetSignal(_) | Self::TargetConflict | Self::TargetFork { .. } => ("t1", "t2"),
        };
        let mut rules = Vec::new();
        if matches!(self, Self::WithTurn | Self::ParallelFork) {
            let p = |x, z| RoadEditingPoint3::try_new(x, 0., z).unwrap();
            let turn = RoadEditingCurveProgram::try_new(
                p(0., 12.),
                vec![RoadEditingCurveSegment::cubic_bezier(
                    p(0., 42.),
                    p(30., 72.),
                    p(70., 72.),
                )],
            )
            .unwrap();
            add_road_editing_approach(builder, "turn-exit", turn, vec![]);
            if matches!(self, Self::ParallelFork) {
                return;
            }
            add_stop(builder, entry, &[exit, "turn-exit"], &mut rules, &[]);
        } else if let Self::TargetFork { stop_m, .. } = self {
            let p = |x, z| RoadEditingPoint3::try_new(x, 0., z).unwrap();
            let z = stop_m - 10.;
            let turn = RoadEditingCurveProgram::try_new(
                p(-3.5, z),
                vec![RoadEditingCurveSegment::cubic_bezier(
                    p(-3.5, z + 30.),
                    p(-33.5, z + 60.),
                    p(-73.5, z + 60.),
                )],
            )
            .unwrap();
            add_road_editing_approach(builder, "turn-exit", turn, vec![]);
            add_stop(builder, entry, &[exit, "turn-exit"], &mut rules, &[]);
        } else {
            add_stop(
                builder,
                entry,
                &[exit],
                &mut rules,
                match self {
                    Self::TargetSignal(phases) => phases,
                    _ => &[],
                },
            );
        }
        if let Self::Both = self {
            add_stop(builder, "t0", &["t1"], &mut rules, &[]);
        }
        let streams = match self {
            Self::TargetConflict => add_target_passages(
                builder,
                [("through-a", "t2", 0.3), ("through-b", "t2", 0.4)],
            ),
            Self::TargetFork { clear_m, .. } => add_target_passages(
                builder,
                [("through", "t2", clear_m), ("turn", "turn-exit", clear_m)],
            ),
            _ => Vec::new(),
        };
        builder
            .add_declaration(D::RightOfWayPolicySet(
                RightOfWayPolicySetInput::try_new(
                    "conflict-policy",
                    RegulationIdentity::try_new("engineering", "fixture-1")
                        .unwrap()
                        .with_source("repository:runtime-fixture-1")
                        .unwrap(),
                    vec![],
                    vec![],
                    streams,
                    rules,
                )
                .unwrap(),
            ))
            .unwrap();
    }
}

/// 参与流的键、出口边，以及冲突段在出口边上的终点（米）。
fn add_target_passages(
    builder: &mut RoadEditingSourceModuleBuilder,
    streams: [(&str, &str, f64); 2],
) -> Vec<PolicyStreamRuleInput> {
    use RoadEditingDeclaration as D;
    let junction = JunctionReference::local("t1").unwrap();
    let zone = ConflictZoneReference::owner_scoped(vec!["t1".into()], "zone").unwrap();
    builder
        .add_declaration(D::ConflictZone(
            ConflictZoneInput::try_new("zone", junction.clone()).unwrap(),
        ))
        .unwrap();
    let mut rules = Vec::new();
    for (key, exit, exit_m) in streams {
        let path =
            ManeuverPathReference::owner_scoped(vec!["t1".into(), exit.into()], "path").unwrap();
        let gate = ManeuverGateReference::owner_scoped(
            vec!["t1".into(), exit.into(), "path".into()],
            "entry",
        )
        .unwrap();
        rules.push(
            PolicyStreamRuleInput::try_new(
                key,
                ParticipantStreamReference::owner_scoped(vec!["t1".into()], key).unwrap(),
                None,
                0,
                vec![],
                None,
                vec![],
            )
            .unwrap(),
        );
        builder
            .add_declaration(D::ParticipantStream(
                ParticipantStreamInput::try_new(
                    key,
                    junction.clone(),
                    path.clone(),
                    vec![ConflictPassageInput::new(
                        laneflow_compiler::road_editing::NetworkVehicleDesign::PASSENGER
                            .author_coverage(),
                        zone.clone(),
                        PathAnchorInput::gate(gate.clone()),
                        PathAnchorInput::interior(1, exit_m).unwrap(),
                    )],
                )
                .unwrap(),
            ))
            .unwrap();
    }
    builder
        .add_conflict_zone_region(
            ConflictZoneRegionInput::try_new(
                zone,
                CanonicalFrameReference::local("frame-main").unwrap(),
                -1.,
                1.,
                [(-4., 33.2), (-3., 33.2), (-3., 33.6), (-4., 33.6)]
                    .map(|(x, z)| RoadEditingPoint2::try_new(x, z).unwrap())
                    .into(),
            )
            .unwrap(),
        )
        .unwrap();
    rules
}

fn add_stop(
    builder: &mut RoadEditingSourceModuleBuilder,
    entry: &str,
    exits: &[&str],
    rules: &mut Vec<PolicyGateRuleInput>,
    phases: &[(&str, SignalAspect, u64)],
) {
    use RoadEditingDeclaration as D;
    let edge = |key: &str| LaneEdgeReference::local(key).unwrap();
    let group = SignalGroupReference::local("through").unwrap();
    let signal = !phases.is_empty();
    if signal {
        builder
            .add_declaration(D::SignalGroup(
                SignalGroupInput::try_new("through").unwrap(),
            ))
            .unwrap();
        builder
            .add_declaration(D::SignalController(
                SignalControllerInput::try_new(
                    "control",
                    0,
                    vec![group.clone()],
                    phases
                        .iter()
                        .map(|&(name, _, _)| {
                            SignalPhaseReference::owner_scoped(vec!["control".into()], name)
                                .unwrap()
                        })
                        .collect(),
                )
                .unwrap(),
            ))
            .unwrap();
        for &(name, aspect, duration_ms) in phases {
            builder
                .add_declaration(D::SignalPhase(
                    SignalPhaseInput::try_new(
                        name,
                        duration_ms,
                        vec![RoadEditingSignalPhaseState::try_new(group.clone(), aspect).unwrap()],
                        SignalControllerReference::local("control").unwrap(),
                    )
                    .unwrap(),
                ))
                .unwrap();
        }
    }
    let approaches = std::iter::once(entry)
        .chain(exits.iter().copied())
        .map(edge)
        .collect();
    builder
        .add_declaration(D::Junction(
            JunctionInput::try_new(entry, approaches, vec![]).unwrap(),
        ))
        .unwrap();
    builder
        .add_declaration(D::StopLine(
            StopLineInput::try_new(entry, edge(entry)).unwrap(),
        ))
        .unwrap();
    for &exit in exits {
        let junction = JunctionReference::local(entry).unwrap();
        let movement = MovementReference::owner_scoped(vec![entry.into()], exit).unwrap();
        let path =
            ManeuverPathReference::owner_scoped(vec![entry.into(), exit.into()], "path").unwrap();
        let gate = ManeuverGateReference::owner_scoped(
            vec![entry.into(), exit.into(), "path".into()],
            "entry",
        )
        .unwrap();
        rules.push(
            PolicyGateRuleInput::try_new(
                exit,
                gate,
                None,
                if signal {
                    GateInterpretation::ProtectedGroup
                } else {
                    GateInterpretation::Uncontrolled
                },
                GateProhibition::None,
                vec![],
            )
            .unwrap(),
        );
        for declaration in [
            D::Movement(MovementInput::try_new(exit, junction, entry, exit).unwrap()),
            D::ManeuverPath(
                ManeuverPathInput::try_new("path", movement, edge(entry), vec![], edge(exit))
                    .unwrap(),
            ),
            D::ManeuverGate(
                ManeuverGateInput::try_new(
                    "entry",
                    path,
                    0,
                    StopLineReference::local(entry).unwrap(),
                    if signal {
                        RoadEditingSignalControl::SignalGroup(group.clone())
                    } else {
                        RoadEditingSignalControl::None
                    },
                )
                .unwrap(),
            ),
        ] {
            builder.add_declaration(declaration).unwrap();
        }
    }
}

pub(super) fn stop_world(stop: SourceStop, direction: RoadEditingLaneDirection) -> TrafficWorld {
    let revision = compile_road_editing_revision(road_module(0., None, direction, Some(stop)));
    let config = WorldConfig::try_new(WorldConfigInput {
        vehicle_capacity: 4,
        route_capacity: 4,
        route_edge_occurrence_capacity: 64,
        route_conflict_occurrence_capacity: 32,
        fixed_delta_time_ms: 100,
    })
    .expect("有效的停止线测试配置");
    install_fixture(revision, config).unwrap()
}

pub(super) fn road_lanes(
    revision: &SharedNetworkRevision,
) -> (RoadSectionOrdinal, &[LaneEdgeOrdinal], &[LaneEdgeOrdinal]) {
    let rel = revision.traffic().relations();
    let section = (0..revision
        .traffic()
        .entity_counts()
        .count(EntityKind::RoadSection))
        .map(RoadSectionOrdinal::from_raw)
        .find(|&section| rel.section_lanes(section).unwrap().len() == 2)
        .unwrap();
    let lanes = rel.section_lanes(section).unwrap();
    (
        section,
        rel.authoring_edge_chain(lanes[0]).unwrap(),
        rel.authoring_edge_chain(lanes[1]).unwrap(),
    )
}

pub(super) fn car_trial(
    revision: &SharedNetworkRevision,
    rear_stations_mm: [u64; 2],
) -> RouteHandoffTrial {
    RouteHandoffTrial {
        profile: revision
            .identity()
            .stable_id(conflict_profile(revision, "car"))
            .unwrap(),
        station_window_mm: [0, 50_000],
        rear_stations_mm,
        speed_m_s: 1.,
        limits: GeometryWorkLimits::STANDARD,
    }
}

#[test]
fn source_stop_line_allows_a_cleared_handoff_and_rejects_an_overlapping_sweep() {
    for (stop, stop_index) in [
        (SourceStop::OnOccurrence, 2),
        (SourceStop::OnContinuation, 3),
    ] {
        let mut world = stop_world(stop, RoadEditingLaneDirection::Forward);
        let revision = world.revision();
        let rel = revision.traffic().relations();
        let (section, src, dst) = road_lanes(&revision);
        let line = rel.stop_line_for_edge(src[stop_index]).unwrap();
        assert_eq!(rel.stop_line(line).unwrap().gates().len(), 1);
        let state = |world: &TrafficWorld| {
            (
                world.command_cursor(),
                world.event_cursor(),
                world.observation_state_sequence(),
                deterministic_state_digest(&world.capture_snapshot().unwrap()).unwrap(),
            )
        };
        let before = state(&world);
        assert_eq!(
            world.register_route(RouteRegisterInput::new(src[..=stop_index].to_vec())),
            Err(RouteError::ManeuverMismatch),
        );

        // 后一次将同一条 30 m 横移向前移 12 m，源侧扫过外包覆盖 35 m 停止线。
        for (start, target_index) in [(4, 1), (16, 2)] {
            let mut edges = src[..=2].to_vec();
            edges.extend_from_slice(&dst[target_index..]);
            assert_eq!(edges.contains(&src[stop_index]), stop_index == 2);
            let binding = world
                .bind_route_handoff(
                    &RouteRegisterInput::new(edges),
                    RouteHandoffOccurrence {
                        revision: revision.network_revision(),
                        source_index: 2,
                        owner: BoundaryOwner::Section(section),
                        left_index: 0,
                        stations_mm: [start + 14, start + 16].map(|m| m * 1_000),
                    },
                )
                .unwrap();
            let trial = car_trial(&revision, [start, start + 30].map(|m| m * 1_000));
            let result = world.preview_route_handoff(&binding, &trial);
            if start == 4 {
                let preview = result.unwrap();
                assert!(matches!(
                    preview.report.outcome,
                    HandoffOutcome::Located { .. }
                ));
                let end = preview
                    .sample_after_travel(0, 30_000, TRAVEL_TOLERANCE_MM, trial.limits)
                    .unwrap()
                    .sample
                    .unwrap()
                    .footprint;
                assert!(end.sides[0].is_none());
                assert_eq!(end.front_side, HandoffLaneSide::Target);
                assert!(end.front.stations_mm()[0] > 35_000);
            } else {
                assert!(matches!(
                    result.unwrap_err(),
                    RouteHandoffTrialError::StopLineUnproven { edge, reason: None, work }
                        if edge == src[stop_index] && work > 0
                ));
            }
        }
        assert_eq!(world.live_routes().count(), 0);
        assert_eq!(state(&world), before);
    }
}

#[test]
fn upstream_stop_line_uses_only_the_maneuver_present_at_this_occurrence() {
    let world = stop_world(SourceStop::Upstream, RoadEditingLaneDirection::Forward);
    let revision = world.revision();
    let (section, src, dst) = road_lanes(&revision);
    let trial = car_trial(&revision, [10_000, 40_000]);
    for (start_index, revisit) in [(0, false), (2, false), (2, true)] {
        let mut edges = src[start_index..=2].to_vec();
        edges.extend_from_slice(&dst[1..]);
        if revisit {
            // 在路线后段回到源车道，第二次经过时选定的同名机动不能替代首次交接。
            edges.push(revision.traffic().successors(dst[2]).unwrap()[0]);
            edges.extend_from_slice(src);
        }
        let binding = world
            .bind_route_handoff(
                &RouteRegisterInput::new(edges),
                RouteHandoffOccurrence {
                    revision: revision.network_revision(),
                    source_index: u32::try_from(2 - start_index).unwrap(),
                    owner: BoundaryOwner::Section(section),
                    left_index: 0,
                    stations_mm: [24_000, 26_000],
                },
            )
            .unwrap();
        let result = world.preview_route_handoff(&binding, &trial);
        if start_index == 0 {
            // 候选经过 22 m 线，来源路线在此处选定完整的 s1 → s2 机动。
            assert!(matches!(
                result.unwrap().report.outcome,
                HandoffOutcome::Located { .. }
            ));
        } else {
            // 从 s2 开始登记，虽然试算几何完全相同，上游 s1 的门没有路线机动。
            assert!(matches!(result.unwrap_err(),
                RouteHandoffTrialError::StopLineUnproven { edge, reason: None, work }
                    if edge == src[1] && work > 0));
        }
    }

    // 同一 22 m 线仍在查询窗口内。这次车辆从 25 m 起步，整个源侧扫过都已经在下游。
    let binding = world
        .bind_route_handoff(
            &RouteRegisterInput::new(vec![src[3], dst[2]]),
            RouteHandoffOccurrence {
                revision: revision.network_revision(),
                source_index: 0,
                owner: BoundaryOwner::Section(section),
                left_index: 0,
                stations_mm: [34_000, 38_000],
            },
        )
        .unwrap();
    let trial = car_trial(&revision, [25_000, 45_000]);
    assert!(matches!(
        world
            .preview_route_handoff(&binding, &trial)
            .unwrap()
            .report
            .outcome,
        HandoffOutcome::Located { .. }
    ));
}
