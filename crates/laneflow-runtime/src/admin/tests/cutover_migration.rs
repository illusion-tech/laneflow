#[path = "cutover_migration/conflict_cutover.rs"]
mod conflict_cutover;
#[path = "cutover_migration/parking_conflict_rebind.rs"]
mod parking_conflict_rebind;
#[path = "cutover_migration/structural.rs"]
mod structural;
use crate::TrafficWorld;
use laneflow_compiler::{
    CompilationUnitBuilder, CompileProfile, Compiler, IidmVehicleProfileInput, LaneEdgeInput,
    LaneEdgeReference, ParkingFacilityInput, ParkingLaneAnchorInput, ParkingSpaceGeometryInput,
    ParkingSpaceInput, ParticipantClassInput, ParticipantClassReference, PortableDiffBase,
    PortableEmissionProvenance, SourceModuleHeader, SourceModuleHeaderInput,
    SyntheticModuleBuilder, VehicleProfileInput, emit_portable_candidate, road_editing as lfre,
};
use laneflow_format::{
    FormatLimits, check_canonical_network_input, check_post_emission_bundle,
    preflight_object_values,
};
use laneflow_static_contract::{
    EntityKind, ExactByteLength, LaneEdgeId, ParticipantStreamOrdinal, PortableObjectKind,
    RightOfWayPolicySetId, SEMANTIC_DIFF_FORMAT_VERSION, Sha256Digest, StableId128,
    VehicleProfileOrdinal,
};
use laneflow_static_network::{
    CanonicalNetworkOrigin, SharedNetworkBuildLimits, SharedNetworkBuildOptions,
    SpatialBuildOption, build_shared_network_revision,
};
use sha2::Digest as _;

use super::*;
use crate::admin::cutover::tests::transaction_tests::revision as conflict_revision;
use crate::admin::format_admission::tests::{
    install_conflict_reservation, world_with_conflict_eligibility, world_with_conflict_reservation,
};
use crate::{
    CUTOVER_DESCRIPTOR_FORMAT_VERSION, CutoverPreflightLimits, CutoverTransactionLimits,
    LfcaOriginBinding, MigrationPolicyKind, NetworkRevisionCutoverDescriptor,
    ParkedVehicleSpawnInput, ParkingTarget, PolicyPin, PoseSource, PublishedLfcaReference,
    ReserveParkingTarget, RouteRegisterInput, SemanticDiffOriginBinding, TickInput,
    VehicleSpawnInput, VehicleStatus, VirtualEntryAnchorSelector, WorldBinding, WorldConfig,
    WorldGeneration, WorldPolicySelection,
};

const BASE: &[u8] = include_bytes!(
    "../../../../laneflow-compiler/tests/fixtures/portable/lfsd-migration/base.lfca"
);
const TARGET: &[u8] = include_bytes!(
    "../../../../laneflow-compiler/tests/fixtures/portable/lfsd-migration/target.lfca"
);
const LFSD_BYTES: &[u8] = include_bytes!(
    "../../../../laneflow-compiler/tests/fixtures/portable/lfsd-migration/expected.lfsd"
);
const ORACLE_BASE: &[u8] = include_bytes!(
    "../../../../laneflow-compiler/tests/fixtures/portable/lfsd-migration/oracle-base.lfca"
);
const ORACLE_TARGET: &[u8] = include_bytes!(
    "../../../../laneflow-compiler/tests/fixtures/portable/lfsd-migration/oracle-target.lfca"
);
const PROFILE_BASE: &[u8] = include_bytes!(
    "../../../../laneflow-compiler/tests/fixtures/portable/lfsd-migration/profile-base.lfca"
);
const PROFILE_TARGET: &[u8] = include_bytes!(
    "../../../../laneflow-compiler/tests/fixtures/portable/lfsd-migration/profile-target.lfca"
);

fn conflict_cutover_test_line(start: (f64, f64), end: (f64, f64)) -> lfre::RoadEditingCurveProgram {
    lfre::RoadEditingCurveProgram::try_new(
        lfre::RoadEditingPoint3::try_new(start.0, 0.0, start.1).expect("curve start"),
        vec![lfre::RoadEditingCurveSegment::line(
            lfre::RoadEditingPoint3::try_new(end.0, 0.0, end.1).expect("curve end"),
        )],
    )
    .expect("line curve")
}

fn conflict_scale_loop() -> lfre::RoadEditingCurveProgram {
    let point = |x, z| lfre::RoadEditingPoint3::try_new(x, 0.0, z).expect("scale point");
    // Keep each closed approach below the 10 km static-contract ceiling while
    // providing enough distinct route length for the 100k population fixture.
    const RADIUS: f64 = 1_500.0;
    const K: f64 = RADIUS * 0.552_284_749_830_793_6;
    const X: f64 = -13.0;
    lfre::RoadEditingCurveProgram::try_new(
        point(X, 0.0),
        vec![
            lfre::RoadEditingCurveSegment::cubic_bezier(
                point(X + K, 0.0),
                point(X + RADIUS, RADIUS - K),
                point(X + RADIUS, RADIUS),
            ),
            lfre::RoadEditingCurveSegment::cubic_bezier(
                point(X + RADIUS, RADIUS + K),
                point(X + K, 2.0 * RADIUS),
                point(X, 2.0 * RADIUS),
            ),
            lfre::RoadEditingCurveSegment::cubic_bezier(
                point(X - K, 2.0 * RADIUS),
                point(X - RADIUS, RADIUS + K),
                point(X - RADIUS, RADIUS),
            ),
            lfre::RoadEditingCurveSegment::cubic_bezier(
                point(X - RADIUS, RADIUS - K),
                point(X - K, 0.0),
                point(X, 0.0),
            ),
        ],
    )
    .expect("scale loop")
}

fn add_conflict_cutover_test_approach(
    module: &mut lfre::RoadEditingSourceModuleBuilder<'_>,
    edge_key: &str,
    geometry: lfre::RoadEditingCurveProgram,
    successors: Vec<lfre::LaneEdgeReference>,
) {
    let alignment_key = format!("{edge_key}-alignment");
    let corridor_key = format!("{edge_key}-corridor");
    let corridor = lfre::RoadCorridorReference::local(&corridor_key).expect("corridor reference");
    let section = lfre::RoadSectionReference::owner_scoped(vec![corridor_key.clone()], "section")
        .expect("section reference");
    let lane = lfre::AuthoringLaneReference::owner_scoped(
        vec![corridor_key.clone(), "section".into()],
        "lane",
    )
    .expect("authoring lane reference");
    let edge = lfre::LaneEdgeReference::local(edge_key).expect("approach edge reference");
    module
        .add_alignment(
            lfre::RoadAlignmentInput::try_new(
                &alignment_key,
                lfre::CanonicalFrameReference::local("frame").expect("frame reference"),
                geometry,
            )
            .expect("road alignment"),
        )
        .expect("add road alignment")
        .add_declaration(lfre::RoadEditingDeclaration::RoadCorridor(
            lfre::RoadCorridorInput::try_new(
                &corridor_key,
                lfre::RoadAlignmentReference::try_new(&alignment_key).expect("alignment reference"),
                0.0,
                lfre::RoadEditingStationEnd::AlignmentEnd,
                section.clone(),
                lane.clone(),
                vec![lfre::RoadEditingCorridorElement::RoadSection(
                    section.clone(),
                )],
            )
            .expect("road corridor"),
        ))
        .expect("add road corridor")
        .add_declaration(lfre::RoadEditingDeclaration::RoadSection(
            lfre::RoadSectionInput::try_new("section", "motorLane", vec![lane], corridor)
                .expect("road section"),
        ))
        .expect("add road section")
        .add_declaration(lfre::RoadEditingDeclaration::AuthoringLane(
            lfre::AuthoringLaneInput::try_new(
                "lane",
                edge,
                lfre::RoadEditingLaneDirection::Forward,
                lfre::LinearWidthProfile::try_new(3.5, 3.5).expect("lane width"),
                None,
                section,
            )
            .expect("authoring lane"),
        ))
        .expect("add authoring lane")
        .add_declaration(lfre::RoadEditingDeclaration::LaneEdge(
            lfre::LaneEdgeInput::try_new(edge_key, 13.0, successors, None)
                .expect("approach lane edge"),
        ))
        .expect("add approach lane edge");
}

pub(crate) fn conflict_cutover_test_module(
    insert_preceding_passage: bool,
    change_stable_passage_exit: bool,
    long_approaches: bool,
    yielding: bool,
) -> lfre::RoadEditingSourceModule {
    conflict_cutover_module_with(
        insert_preceding_passage,
        change_stable_passage_exit,
        long_approaches,
        yielding,
        |_| {},
    )
}

fn conflict_cutover_module_with(
    insert_preceding_passage: bool,
    change_stable_passage_exit: bool,
    long_approaches: bool,
    yielding: bool,
    extend: impl FnOnce(&mut lfre::RoadEditingSourceModuleBuilder<'_>),
) -> lfre::RoadEditingSourceModule {
    let limits = if long_approaches {
        CompileProfile::single_network_1m_stable_entities()
    } else {
        CompileProfile::single_network_10k_stable_entities()
    };
    let header = lfre::RoadEditingModuleHeader::try_new(
        lfre::NetworkVehicleDesign::PASSENGER,
        "city/runtime-live-conflict-cutover",
        "runtime-live-conflict-cutover.lfre",
        Vec::new(),
        lfre::RoadEditingProvenance::direct("runtime live Conflict cutover fixture")
            .expect("provenance"),
    )
    .expect("Road Editing header");
    let mut module = lfre::RoadEditingSourceModuleBuilder::new(
        header,
        laneflow_compiler::GeometryAccuracyProfile::Balanced5Cm,
        laneflow_compiler::GeometryDirectionProfile::Balanced2Deg,
        &limits,
    )
    .expect("Road Editing builder");
    let junction = lfre::JunctionReference::local("crossing").expect("junction reference");
    let frame = lfre::CanonicalFrameReference::local("frame").expect("frame reference");
    let path = lfre::ManeuverPathReference::owner_scoped(
        vec!["crossing".into(), "through".into()],
        "path",
    )
    .expect("path reference");
    let gate = lfre::ManeuverGateReference::owner_scoped(
        vec!["crossing".into(), "through".into(), "path".into()],
        "admission",
    )
    .expect("Gate reference");
    let other_path = lfre::ManeuverPathReference::owner_scoped(
        vec!["crossing".into(), "other-through".into()],
        "other-path",
    )
    .expect("other path reference");
    let other_gate = lfre::ManeuverGateReference::owner_scoped(
        vec![
            "crossing".into(),
            "other-through".into(),
            "other-path".into(),
        ],
        "other-admission",
    )
    .expect("other Gate reference");
    let stable_zone =
        lfre::ConflictZoneReference::owner_scoped(vec!["crossing".into()], "z-stable")
            .expect("stable zone reference");
    let inserted_zone =
        lfre::ConflictZoneReference::owner_scoped(vec!["crossing".into()], "a-inserted")
            .expect("inserted zone reference");

    module
        .add_declaration(lfre::RoadEditingDeclaration::CanonicalFrame(
            lfre::CanonicalFrameInput::try_new("frame").expect("canonical frame"),
        ))
        .expect("add frame");
    if long_approaches {
        for index in 0..70 {
            let edge = format!("scale-stem-{index:02}");
            let successor = if index == 69 {
                "entry".to_owned()
            } else {
                format!("scale-stem-{:02}", index + 1)
            };
            add_conflict_cutover_test_approach(
                &mut module,
                &edge,
                conflict_scale_loop(),
                vec![lfre::LaneEdgeReference::local(successor).expect("scale successor")],
            );
        }
    }
    add_conflict_cutover_test_approach(
        &mut module,
        "entry",
        conflict_cutover_test_line((-13.0, 0.0), (0.0, 0.0)),
        Vec::new(),
    );
    add_conflict_cutover_test_approach(
        &mut module,
        "exit",
        conflict_cutover_test_line((13.0, 0.0), (26.0, 0.0)),
        Vec::new(),
    );
    add_conflict_cutover_test_approach(
        &mut module,
        "other-entry",
        conflict_cutover_test_line((0.0, -13.0), (0.0, 0.0)),
        Vec::new(),
    );
    add_conflict_cutover_test_approach(
        &mut module,
        "other-exit",
        conflict_cutover_test_line((0.0, 13.0), (0.0, 26.0)),
        Vec::new(),
    );
    module
        .add_declaration(lfre::RoadEditingDeclaration::LaneEdge(
            lfre::LaneEdgeInput::try_new(
                "internal",
                13.0,
                Vec::new(),
                Some(conflict_cutover_test_line((0.0, 0.0), (13.0, 0.0))),
            )
            .expect("internal lane edge"),
        ))
        .expect("add internal lane edge")
        .add_declaration(lfre::RoadEditingDeclaration::LaneEdge(
            lfre::LaneEdgeInput::try_new(
                "other-internal",
                13.0,
                Vec::new(),
                Some(conflict_cutover_test_line((0.0, 0.0), (0.0, 13.0))),
            )
            .expect("other internal lane edge"),
        ))
        .expect("add other internal lane edge");
    module
        .add_declaration(lfre::RoadEditingDeclaration::Junction(
            lfre::JunctionInput::try_new(
                "crossing",
                ["entry", "exit", "other-entry", "other-exit"]
                    .into_iter()
                    .map(|edge| lfre::LaneEdgeReference::local(edge).expect("approach"))
                    .collect(),
                ["internal", "other-internal"]
                    .into_iter()
                    .map(|edge| lfre::LaneEdgeReference::local(edge).expect("internal"))
                    .collect(),
            )
            .expect("junction"),
        ))
        .expect("add junction")
        .add_declaration(lfre::RoadEditingDeclaration::Movement(
            lfre::MovementInput::try_new("through", junction.clone(), "entry", "exit")
                .expect("movement"),
        ))
        .expect("add movement")
        .add_declaration(lfre::RoadEditingDeclaration::ManeuverPath(
            lfre::ManeuverPathInput::try_new(
                "path",
                lfre::MovementReference::owner_scoped(vec!["crossing".into()], "through")
                    .expect("movement reference"),
                lfre::LaneEdgeReference::local("entry").expect("entry"),
                vec![lfre::LaneEdgeReference::local("internal").expect("internal")],
                lfre::LaneEdgeReference::local("exit").expect("exit"),
            )
            .expect("maneuver path"),
        ))
        .expect("add maneuver path")
        .add_declaration(lfre::RoadEditingDeclaration::StopLine(
            lfre::StopLineInput::try_new(
                "stop",
                lfre::LaneEdgeReference::local("entry").expect("stop edge"),
            )
            .expect("stop line"),
        ))
        .expect("add stop line")
        .add_declaration(lfre::RoadEditingDeclaration::ManeuverGate(
            lfre::ManeuverGateInput::try_new(
                "admission",
                path.clone(),
                0,
                lfre::StopLineReference::local("stop").expect("stop line reference"),
                lfre::RoadEditingSignalControl::None,
            )
            .expect("maneuver Gate"),
        ))
        .expect("add maneuver Gate")
        .add_declaration(lfre::RoadEditingDeclaration::Movement(
            lfre::MovementInput::try_new(
                "other-through",
                junction.clone(),
                "other-entry",
                "other-exit",
            )
            .expect("other movement"),
        ))
        .expect("add other movement")
        .add_declaration(lfre::RoadEditingDeclaration::ManeuverPath(
            lfre::ManeuverPathInput::try_new(
                "other-path",
                lfre::MovementReference::owner_scoped(vec!["crossing".into()], "other-through")
                    .expect("other movement reference"),
                lfre::LaneEdgeReference::local("other-entry").expect("other entry"),
                vec![lfre::LaneEdgeReference::local("other-internal").expect("other internal")],
                lfre::LaneEdgeReference::local("other-exit").expect("other exit"),
            )
            .expect("other maneuver path"),
        ))
        .expect("add other maneuver path")
        .add_declaration(lfre::RoadEditingDeclaration::StopLine(
            lfre::StopLineInput::try_new(
                "other-stop",
                lfre::LaneEdgeReference::local("other-entry").expect("other stop edge"),
            )
            .expect("other stop line"),
        ))
        .expect("add other stop line")
        .add_declaration(lfre::RoadEditingDeclaration::ManeuverGate(
            lfre::ManeuverGateInput::try_new(
                "other-admission",
                other_path.clone(),
                0,
                lfre::StopLineReference::local("other-stop").expect("other stop line reference"),
                lfre::RoadEditingSignalControl::None,
            )
            .expect("other maneuver Gate"),
        ))
        .expect("add other maneuver Gate")
        .add_declaration(lfre::RoadEditingDeclaration::ConflictZone(
            lfre::ConflictZoneInput::try_new("z-stable", junction.clone()).expect("stable zone"),
        ))
        .expect("add stable zone");
    if insert_preceding_passage {
        module
            .add_declaration(lfre::RoadEditingDeclaration::ConflictZone(
                lfre::ConflictZoneInput::try_new("a-inserted", junction.clone())
                    .expect("inserted zone"),
            ))
            .expect("add inserted zone");
    }
    let stable_passage = lfre::ConflictPassageInput::new(
        lfre::NetworkVehicleDesign::PASSENGER.author_coverage(),
        stable_zone.clone(),
        lfre::PathAnchorInput::interior(1, 3.0).expect("stable entry"),
        lfre::PathAnchorInput::interior(1, if change_stable_passage_exit { 9.0 } else { 8.0 })
            .expect("stable exit"),
    );
    module
        .add_declaration(lfre::RoadEditingDeclaration::ParticipantStream(
            lfre::ParticipantStreamInput::try_new(
                "stream",
                junction.clone(),
                path.clone(),
                vec![stable_passage],
            )
            .expect("participant stream"),
        ))
        .expect("add participant stream");
    let other_stable_passage = lfre::ConflictPassageInput::new(
        lfre::NetworkVehicleDesign::PASSENGER.author_coverage(),
        stable_zone.clone(),
        lfre::PathAnchorInput::interior(1, 3.5).expect("other stable entry"),
        lfre::PathAnchorInput::interior(1, 7.5).expect("other stable exit"),
    );
    let other_passages = if insert_preceding_passage {
        vec![
            lfre::ConflictPassageInput::new(
                lfre::NetworkVehicleDesign::PASSENGER.author_coverage(),
                inserted_zone.clone(),
                lfre::PathAnchorInput::interior(1, 1.2).expect("other inserted entry"),
                lfre::PathAnchorInput::interior(1, 1.8).expect("other inserted exit"),
            ),
            other_stable_passage,
        ]
    } else {
        vec![other_stable_passage]
    };
    module
        .add_declaration(lfre::RoadEditingDeclaration::ParticipantStream(
            lfre::ParticipantStreamInput::try_new(
                "other-stream",
                junction.clone(),
                other_path.clone(),
                other_passages,
            )
            .expect("other participant stream"),
        ))
        .expect("add other participant stream");
    if insert_preceding_passage {
        module
            .add_declaration(lfre::RoadEditingDeclaration::ParticipantStream(
                lfre::ParticipantStreamInput::try_new(
                    "inserted-stream",
                    junction.clone(),
                    other_path.clone(),
                    vec![lfre::ConflictPassageInput::new(
                        lfre::NetworkVehicleDesign::PASSENGER.author_coverage(),
                        inserted_zone.clone(),
                        lfre::PathAnchorInput::interior(1, 1.3).expect("inserted peer entry"),
                        lfre::PathAnchorInput::interior(1, 1.7).expect("inserted peer exit"),
                    )],
                )
                .expect("inserted peer stream"),
            ))
            .expect("add inserted peer stream");
    }
    for (zone, min_x, max_x) in [(stable_zone, -1.0, 1.0), (inserted_zone, -3.0, -2.0)]
        .into_iter()
        .take(if insert_preceding_passage { 2 } else { 1 })
    {
        module
            .add_conflict_zone_region(
                lfre::ConflictZoneRegionInput::try_new(
                    zone,
                    frame.clone(),
                    -1.0,
                    1.0,
                    [(min_x, -1.0), (max_x, -1.0), (max_x, 1.0), (min_x, 1.0)]
                        .into_iter()
                        .map(|(x, z)| lfre::RoadEditingPoint2::try_new(x, z).expect("region point"))
                        .collect(),
                )
                .expect("conflict zone region"),
            )
            .expect("add conflict zone region");
    }
    let stream_rule = |stream| {
        let yield_to = (yielding && stream == "stream")
            .then(|| {
                lfre::ParticipantStreamReference::owner_scoped(
                    vec!["crossing".into()],
                    "other-stream",
                )
                .expect("yield target")
            })
            .into_iter()
            .collect();
        lfre::PolicyStreamRuleInput::try_new(
            stream,
            lfre::ParticipantStreamReference::owner_scoped(vec!["crossing".into()], stream)
                .expect("stream reference"),
            None,
            i32::from(stream == "other-stream"),
            yield_to,
            (yielding && stream == "stream").then(|| "calibration-gap".to_owned()),
            vec![],
        )
        .expect("stream policy")
    };
    let mut policy_streams = vec![stream_rule("stream"), stream_rule("other-stream")];
    if insert_preceding_passage {
        policy_streams.push(stream_rule("inserted-stream"));
    }
    let participant =
        lfre::ParticipantClassReference::local("road-user").expect("participant class");
    module
        .add_declaration(lfre::RoadEditingDeclaration::ParticipantClass(
            lfre::ParticipantClassInput::try_new("road-user").expect("participant class"),
        ))
        .expect("add participant class")
        .add_declaration(lfre::RoadEditingDeclaration::VehicleProfile(
            lfre::VehicleProfileInput::try_new(
                "car",
                participant,
                lfre::IidmVehicleProfileInput::try_new(4.5, 13.0, 2.0, 1.5, 1.5, 2.0, 4.0)
                    .expect("vehicle profile"),
                laneflow_synth_generator::PASSENGER_CAR_GEOMETRY,
            )
            .expect("vehicle profile"),
        ))
        .expect("add vehicle profile")
        .add_declaration(lfre::RoadEditingDeclaration::RightOfWayPolicySet(
            lfre::RightOfWayPolicySetInput::try_new(
                "policy",
                laneflow_compiler::RegulationIdentity::try_new("engineering", "fixture-1")
                    .expect("regulation")
                    .with_source("repository:runtime-live-conflict-cutover")
                    .expect("regulation source"),
                vec![],
                yielding
                    .then(|| {
                        lfre::PolicyGapProfileInput::try_new(
                            "calibration-gap",
                            "fixture-1",
                            500,
                            500,
                            100,
                        )
                        .expect("calibration gap")
                    })
                    .into_iter()
                    .collect(),
                policy_streams,
                vec![
                    lfre::PolicyGateRuleInput::try_new(
                        "admission",
                        gate,
                        None,
                        laneflow_compiler::GateInterpretation::Uncontrolled,
                        laneflow_compiler::GateProhibition::None,
                        vec![],
                    )
                    .expect("Gate policy"),
                    lfre::PolicyGateRuleInput::try_new(
                        "other-admission",
                        other_gate,
                        None,
                        laneflow_compiler::GateInterpretation::Uncontrolled,
                        laneflow_compiler::GateProhibition::None,
                        vec![],
                    )
                    .expect("other Gate policy"),
                ],
            )
            .expect("right-of-way policy"),
        ))
        .expect("add right-of-way policy");
    extend(&mut module);
    module.finish().expect("Road Editing module")
}

pub(crate) fn conflict_scale_revision() -> Arc<SharedNetworkRevision> {
    conflict_frontier_revision(false, true)
}

/// 冲突 fixture 共享静态路网按参数在进程内只构建一次：全管线（Road Editing
/// 来源写入 → 编译 → 可移植发射与后发射检查 → 建网）是测试套件主成本
/// （#748 成本契约）；测试只读共享修订，世界状态由各测试自建。
type ConflictRevisionCache = std::collections::BTreeMap<(bool, bool), Arc<SharedNetworkRevision>>;

static CONFLICT_FRONTIER_CACHE: std::sync::LazyLock<std::sync::Mutex<ConflictRevisionCache>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::BTreeMap::new()));

pub(crate) fn conflict_frontier_revision(
    multiple_passages: bool,
    long_approaches: bool,
) -> Arc<SharedNetworkRevision> {
    CONFLICT_FRONTIER_CACHE
        .lock()
        .unwrap()
        .entry((multiple_passages, long_approaches))
        .or_insert_with(|| build_conflict_frontier_revision(multiple_passages, long_approaches))
        .clone()
}

/// 绕过缓存的全新构建入口（缓存实现与 #748 等价性测试使用）。
fn build_conflict_frontier_revision(
    multiple_passages: bool,
    long_approaches: bool,
) -> Arc<SharedNetworkRevision> {
    let limits = CompileProfile::single_network_1m_stable_entities();
    let source = lfre::RoadEditingSourceWriter::new(&limits)
        .write(conflict_cutover_test_module(
            multiple_passages,
            false,
            long_approaches,
            true,
        ))
        .expect("Conflict scale Road Editing source");
    let input = lfre::RoadEditingModuleInput::try_new(
        "runtime-live-conflict-cutover.lfre",
        source.as_bytes(),
        None,
    )
    .expect("Conflict scale Road Editing input");
    let mut unit = CompilationUnitBuilder::new(limits);
    unit.add_road_editing_module(input)
        .expect("Conflict scale module admission");
    let output = Compiler::new()
        .compile(unit.build().expect("Conflict scale compilation unit"))
        .unwrap_or_else(|bundle| {
            panic!(
                "Conflict scale compile diagnostics: {:?}",
                bundle
                    .diagnostics()
                    .iter()
                    .map(|diagnostic| (diagnostic.code(), diagnostic.payload()))
                    .collect::<Vec<_>>()
            )
        });
    let provenance = PortableEmissionProvenance::try_new("runtime-conflict-scale-v1")
        .expect("Conflict scale provenance");
    let candidate = emit_portable_candidate(
        &output,
        &provenance,
        FormatLimits::HARD,
        PortableDiffBase::Genesis,
    )
    .expect("Conflict scale portable candidate");
    let checked = check_post_emission_bundle(
        candidate.canonical_artifact().bytes(),
        candidate.source_map().bytes(),
        candidate.semantic_diff().bytes(),
        candidate.expected_semantic_diff_base(),
        FormatLimits::HARD,
    )
    .expect("Conflict scale checked bundle");
    build_shared_network_revision(
        checked.canonical_network_input(),
        SharedNetworkBuildOptions::new(
            SpatialBuildOption::Omit,
            SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
        ),
    )
    .expect("Conflict scale shared revision")
}

/// 缓存只复用构建产物，不改变 fixture 内容：命中必须返回同一 `Arc`，且与
/// 全新构建产出同一 `NetworkRevisionId`（#748 等价性护栏）。
#[test]
fn conflict_frontier_cache_matches_fresh_build() {
    let cached = conflict_frontier_revision(false, true);
    let cached_again = conflict_frontier_revision(false, true);
    assert!(
        Arc::ptr_eq(&cached, &cached_again),
        "cache hit must reuse the same revision"
    );
    let fresh = build_conflict_frontier_revision(false, true);
    assert_eq!(
        cached.network_revision(),
        fresh.network_revision(),
        "cached and fresh revisions must be identical"
    );
}

pub(crate) fn conflict_scale_world(
    revision: Arc<SharedNetworkRevision>,
    vehicle_count: u32,
) -> TrafficWorld {
    conflict_scale_world_with_route_capacity(revision, vehicle_count, 1)
}

pub(crate) fn conflict_scale_world_with_route_capacity(
    revision: Arc<SharedNetworkRevision>,
    vehicle_count: u32,
    route_capacity: u32,
) -> TrafficWorld {
    conflict_scale_world_with_identity(
        revision,
        vehicle_count,
        route_capacity,
        u64::from(vehicle_count),
    )
}

/// 同 `conflict_scale_world_with_route_capacity`，但显式指定世界身份。
/// 故障注入按世界身份隔离（#792）：启用注入的测试世界必须使用独占
/// 身份；同测试内需要快照对拍的多个世界共享同一身份。
pub(crate) fn conflict_scale_world_with_identity(
    revision: Arc<SharedNetworkRevision>,
    vehicle_count: u32,
    route_capacity: u32,
    world_id: u64,
) -> TrafficWorld {
    const SPACING_MM: u64 = 6_500;

    let stream = revision
        .conflict()
        .participant_stream(ParticipantStreamOrdinal::from_raw(0))
        .expect("Conflict scale stream");
    let cycle = revision
        .traffic()
        .maneuvers()
        .maneuver_path(stream.maneuver_path())
        .expect("Conflict scale path")
        .edges()
        .to_vec();
    assert_eq!(cycle.len(), 3);
    let mut route_edges = (0..70)
        .map(|index| {
            let stable = laneflow_compiler::derive_canonical_stable_id_v1(
                EntityKind::LaneEdge,
                "city/runtime-live-conflict-cutover",
                &format!("scale-stem-{index:02}"),
            )
            .expect("Conflict scale stem identity");
            revision
                .identity()
                .ordinal(LaneEdgeId::from_untyped(stable))
                .expect("Conflict scale stem ordinal")
        })
        .collect::<Vec<_>>();
    route_edges.extend_from_slice(&cycle);
    let span_mm = u64::from(vehicle_count.saturating_sub(1))
        .checked_mul(SPACING_MM)
        .and_then(|span| span.checked_add(1))
        .expect("Conflict scale population span");
    let route_lengths = route_edges
        .iter()
        .map(|edge| u64::from(revision.traffic().lane_lengths_millimetres()[edge.index()]))
        .collect::<Vec<_>>();
    let mut route_ends = Vec::with_capacity(route_lengths.len());
    let mut route_length_mm = 0_u64;
    for length in &route_lengths {
        route_length_mm = route_length_mm.checked_add(*length).expect("route length");
        route_ends.push(route_length_mm);
    }
    let entry_route_index = 70_usize;
    let entry_end_mm = route_ends[entry_route_index];
    assert!(entry_end_mm > span_mm);

    let origin = *revision.canonical_origin();
    let mut world = TrafficWorld::install(crate::WorldInstallInput {
        revision: Arc::clone(&revision),
        config: WorldConfig::try_new(crate::WorldConfigInput {
            vehicle_capacity: vehicle_count,
            route_capacity,
            route_edge_occurrence_capacity: route_edges.len() as u64 * u64::from(route_capacity),
            route_conflict_occurrence_capacity: u64::from(route_capacity),
            fixed_delta_time_ms: 4,
        })
        .expect("有效的交通配置"),
        execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
        source: CommittedNetworkSource::Published {
            reference: PublishedLfcaReference::new(
                "fixture://conflict-scale",
                origin.canonical_artifact_digest(),
                origin.canonical_artifact_byte_length(),
                origin.network_revision(),
            )
            .expect("Conflict scale source"),
        },
        world_id: crate::WorldId::new(world_id),
        policy_selection: WorldPolicySelection::Pinned(PolicyPin {
            policy: RightOfWayPolicySetId::from_untyped(
                laneflow_compiler::derive_canonical_stable_id_v1(
                    EntityKind::RightOfWayPolicySet,
                    "city/runtime-live-conflict-cutover",
                    "policy",
                )
                .expect("Conflict scale policy identity"),
            ),
        }),
    })
    .expect("Conflict scale world install");
    let route = world
        .register_route(RouteRegisterInput::new(route_edges))
        .expect("Conflict scale route");
    let profile = VehicleProfileOrdinal::from_raw(0);
    let profile_view = world
        .traffic()
        .relations()
        .vehicle_profile(profile)
        .expect("Conflict scale vehicle profile");
    let profile_class = profile_view.class();
    let profile_length_mm = profile_view.length_mm();
    let frontmost_mm = entry_end_mm - 1;
    for update_sequence in 0..vehicle_count {
        let absolute_mm = frontmost_mm
            .checked_sub(u64::from(update_sequence) * SPACING_MM)
            .expect("Conflict scale route has room");
        let route_edge_index = route_ends.partition_point(|end| *end <= absolute_mm);
        let edge_start_mm = route_edge_index
            .checked_sub(1)
            .map_or(0, |previous| route_ends[previous]);
        let progress_mm =
            u32::try_from(absolute_mm - edge_start_mm).expect("Conflict scale edge progress");
        let route_edge_index =
            u32::try_from(route_edge_index).expect("Conflict scale route occurrence");
        let handle = VehicleHandle::new(update_sequence, 0);
        world.state.committed.vehicles.push(VehicleSlot {
            generation: 0,
            state: Some(VehicleState {
                handle,
                profile,
                class: profile_class,
                route,
                route_edge_index,
                progress_mm,
                carry_um: 999,
                speed_mm_s: 10_000,
                length_mm: profile_length_mm,
                status: VehicleStatus::Active,
                maneuver_traversal: None,
                waiting_membership: None,
            }),
        });
        world.state.committed.live_order.push(handle);
        world.state.derived.active_order.push(handle);
    }
    world.state.committed.routes[route.index() as usize].live_vehicles = vehicle_count;
    world
        .state
        .rebuild_occupancy_index()
        .expect("Conflict scale occupancy");
    world
}

/// 带信号控制器的短路口。`green_ms = None` 时整个周期都是红灯。
/// `green_first` 为真时绿灯在前，红灯释放要绕回下一周期。
pub(crate) fn signal_frontier_world(
    red_ms: u64,
    green_ms: Option<u64>,
    green_first: bool,
) -> (TrafficWorld, crate::RouteHandle) {
    let limits = CompileProfile::single_network_1m_stable_entities();
    let header = lfre::RoadEditingModuleHeader::try_new(
        lfre::NetworkVehicleDesign::PASSENGER,
        "city/runtime-signal-frontier",
        "runtime-signal-frontier.lfre",
        Vec::new(),
        lfre::RoadEditingProvenance::direct("runtime signal frontier fixture").expect("provenance"),
    )
    .expect("signal frontier header");
    let mut module = lfre::RoadEditingSourceModuleBuilder::new(
        header,
        laneflow_compiler::GeometryAccuracyProfile::Balanced5Cm,
        laneflow_compiler::GeometryDirectionProfile::Balanced2Deg,
        &limits,
    )
    .expect("signal frontier builder");
    let frame = lfre::CanonicalFrameReference::local("frame").expect("frame");
    module
        .add_declaration(lfre::RoadEditingDeclaration::CanonicalFrame(
            lfre::CanonicalFrameInput::try_new("frame").expect("frame"),
        ))
        .expect("add frame");
    let group = lfre::SignalGroupReference::local("gate-signal").expect("signal group");
    let groups = vec![group.clone()];
    let mut phase_keys = Vec::new();
    let mut phase_red = Vec::new();
    if green_ms.is_some() {
        if green_first {
            phase_keys.push("green");
            phase_red.push(false);
            phase_keys.push("red");
            phase_red.push(true);
        } else {
            phase_keys.push("red");
            phase_red.push(true);
            phase_keys.push("green");
            phase_red.push(false);
        }
    } else {
        phase_keys.push("red");
        phase_red.push(true);
    }
    module
        .add_declaration(lfre::RoadEditingDeclaration::SignalGroup(
            lfre::SignalGroupInput::try_new("gate-signal").expect("signal group"),
        ))
        .expect("add signal group")
        .add_declaration(lfre::RoadEditingDeclaration::SignalController(
            lfre::SignalControllerInput::try_new(
                "gate-controller",
                0,
                groups,
                phase_keys
                    .iter()
                    .copied()
                    .map(|key| {
                        lfre::SignalPhaseReference::owner_scoped(
                            vec!["gate-controller".into()],
                            key,
                        )
                        .expect("phase reference")
                    })
                    .collect(),
            )
            .expect("signal controller"),
        ))
        .expect("add signal controller");
    let durations = match green_ms {
        Some(green_ms) if green_first => vec![green_ms, red_ms],
        Some(green_ms) => vec![red_ms, green_ms],
        None => vec![red_ms],
    };
    for ((key, red), duration) in phase_keys.iter().copied().zip(phase_red).zip(durations) {
        module
            .add_declaration(lfre::RoadEditingDeclaration::SignalPhase(
                lfre::SignalPhaseInput::try_new(
                    key,
                    duration,
                    vec![
                        lfre::RoadEditingSignalPhaseState::try_new(
                            group.clone(),
                            if red {
                                laneflow_static_contract::SignalAspect::Red
                            } else {
                                laneflow_static_contract::SignalAspect::Green
                            },
                        )
                        .expect("phase state"),
                    ],
                    lfre::SignalControllerReference::local("gate-controller")
                        .expect("controller reference"),
                )
                .expect("signal phase"),
            ))
            .expect("add signal phase");
    }
    module
        .add_declaration(lfre::RoadEditingDeclaration::LaneEdge(
            lfre::LaneEdgeInput::try_new(
                "internal",
                13.0,
                Vec::new(),
                Some(conflict_cutover_test_line((0.0, 0.0), (13.0, 0.0))),
            )
            .expect("internal lane edge"),
        ))
        .expect("add internal lane edge");
    for (edge, start, end) in [
        ("entry", (-13.0, 0.0), (0.0, 0.0)),
        ("exit", (13.0, 0.0), (26.0, 0.0)),
    ] {
        add_conflict_cutover_test_approach(
            &mut module,
            edge,
            conflict_cutover_test_line(start, end),
            Vec::new(),
        );
    }
    let junction = lfre::JunctionReference::local("crossing").expect("junction");
    let path = lfre::ManeuverPathReference::owner_scoped(
        vec!["crossing".into(), "through".into()],
        "path",
    )
    .expect("path");
    let gate = lfre::ManeuverGateReference::owner_scoped(
        vec!["crossing".into(), "through".into(), "path".into()],
        "admission",
    )
    .expect("gate");
    let gate_zone = lfre::ConflictZoneReference::owner_scoped(vec!["crossing".into()], "z-gate")
        .expect("gate zone");
    module
        .add_declaration(lfre::RoadEditingDeclaration::Junction(
            lfre::JunctionInput::try_new(
                "crossing",
                ["entry", "exit"]
                    .into_iter()
                    .map(|edge| lfre::LaneEdgeReference::local(edge).expect("approach"))
                    .collect(),
                ["internal"]
                    .into_iter()
                    .map(|edge| lfre::LaneEdgeReference::local(edge).expect("internal"))
                    .collect(),
            )
            .expect("junction"),
        ))
        .expect("add junction")
        .add_declaration(lfre::RoadEditingDeclaration::Movement(
            lfre::MovementInput::try_new("through", junction.clone(), "entry", "exit")
                .expect("movement"),
        ))
        .expect("add movement")
        .add_declaration(lfre::RoadEditingDeclaration::ManeuverPath(
            lfre::ManeuverPathInput::try_new(
                "path",
                lfre::MovementReference::owner_scoped(vec!["crossing".into()], "through")
                    .expect("movement"),
                lfre::LaneEdgeReference::local("entry").expect("entry"),
                vec![lfre::LaneEdgeReference::local("internal").expect("internal")],
                lfre::LaneEdgeReference::local("exit").expect("exit"),
            )
            .expect("path"),
        ))
        .expect("add path")
        .add_declaration(lfre::RoadEditingDeclaration::StopLine(
            lfre::StopLineInput::try_new(
                "stop",
                lfre::LaneEdgeReference::local("entry").expect("stop edge"),
            )
            .expect("stop"),
        ))
        .expect("add stop")
        .add_declaration(lfre::RoadEditingDeclaration::ManeuverGate(
            lfre::ManeuverGateInput::try_new(
                "admission",
                path.clone(),
                0,
                lfre::StopLineReference::local("stop").expect("stop"),
                lfre::RoadEditingSignalControl::SignalGroup(group),
            )
            .expect("gate"),
        ))
        .expect("add gate")
        .add_declaration(lfre::RoadEditingDeclaration::ConflictZone(
            lfre::ConflictZoneInput::try_new("z-gate", junction.clone()).expect("gate zone"),
        ))
        .expect("add gate zone")
        .add_declaration(lfre::RoadEditingDeclaration::ParticipantStream(
            lfre::ParticipantStreamInput::try_new(
                "stream",
                junction.clone(),
                path.clone(),
                vec![lfre::ConflictPassageInput::new(
                    lfre::NetworkVehicleDesign::PASSENGER.author_coverage(),
                    gate_zone.clone(),
                    lfre::PathAnchorInput::interior(1, 0.05).expect("gate entry"),
                    lfre::PathAnchorInput::interior(1, 1.0).expect("gate exit"),
                )],
            )
            .expect("stream"),
        ))
        .expect("add stream")
        .add_declaration(lfre::RoadEditingDeclaration::ParticipantStream(
            lfre::ParticipantStreamInput::try_new(
                "peer",
                junction,
                path,
                vec![lfre::ConflictPassageInput::new(
                    lfre::NetworkVehicleDesign::PASSENGER.author_coverage(),
                    gate_zone.clone(),
                    lfre::PathAnchorInput::interior(1, 0.2).expect("peer entry"),
                    lfre::PathAnchorInput::interior(1, 0.8).expect("peer exit"),
                )],
            )
            .expect("peer stream"),
        ))
        .expect("add peer stream");
    module
        .add_conflict_zone_region(
            lfre::ConflictZoneRegionInput::try_new(
                gate_zone,
                frame,
                -1.0,
                1.0,
                [(-1.0, -1.0), (0.0, -1.0), (0.0, 1.0), (-1.0, 1.0)]
                    .into_iter()
                    .map(|(x, z)| lfre::RoadEditingPoint2::try_new(x, z).expect("region point"))
                    .collect(),
            )
            .expect("region"),
        )
        .expect("add region");
    let participant =
        lfre::ParticipantClassReference::local("road-user").expect("participant class");
    let stream_ref =
        lfre::ParticipantStreamReference::owner_scoped(vec!["crossing".into()], "stream")
            .expect("stream reference");
    let peer_ref = lfre::ParticipantStreamReference::owner_scoped(vec!["crossing".into()], "peer")
        .expect("peer reference");
    module
        .add_declaration(lfre::RoadEditingDeclaration::ParticipantClass(
            lfre::ParticipantClassInput::try_new("road-user").expect("class"),
        ))
        .expect("add class")
        .add_declaration(lfre::RoadEditingDeclaration::VehicleProfile(
            lfre::VehicleProfileInput::try_new(
                "car",
                participant,
                lfre::IidmVehicleProfileInput::try_new(4.5, 13.0, 2.0, 1.5, 1.5, 2.0, 4.0)
                    .expect("profile"),
                laneflow_synth_generator::PASSENGER_CAR_GEOMETRY,
            )
            .expect("profile"),
        ))
        .expect("add profile")
        .add_declaration(lfre::RoadEditingDeclaration::RightOfWayPolicySet(
            lfre::RightOfWayPolicySetInput::try_new(
                "policy",
                laneflow_compiler::RegulationIdentity::try_new("engineering", "fixture-1")
                    .expect("regulation")
                    .with_source("repository:runtime-signal-frontier")
                    .expect("regulation source"),
                vec![],
                vec![
                    lfre::PolicyGapProfileInput::try_new(
                        "signal-gap",
                        "fixture-1",
                        5_000,
                        500,
                        1_000,
                    )
                    .expect("gap"),
                ],
                vec![
                    lfre::PolicyStreamRuleInput::try_new(
                        "stream",
                        stream_ref,
                        None,
                        0,
                        vec![peer_ref],
                        Some("signal-gap".to_owned()),
                        vec![],
                    )
                    .expect("stream rule"),
                    lfre::PolicyStreamRuleInput::try_new(
                        "peer",
                        lfre::ParticipantStreamReference::owner_scoped(
                            vec!["crossing".into()],
                            "peer",
                        )
                        .expect("peer rule stream"),
                        None,
                        1,
                        Vec::new(),
                        None,
                        vec![],
                    )
                    .expect("peer rule"),
                ],
                vec![
                    lfre::PolicyGateRuleInput::try_new(
                        "admission",
                        gate,
                        None,
                        laneflow_compiler::GateInterpretation::ProtectedGroup,
                        laneflow_compiler::GateProhibition::None,
                        vec![],
                    )
                    .expect("gate rule"),
                ],
            )
            .expect("policy"),
        ))
        .expect("add policy");
    let finished = module.finish().expect("signal frontier module");
    let source = lfre::RoadEditingSourceWriter::new(&limits)
        .write(finished)
        .expect("signal frontier source");
    let input = lfre::RoadEditingModuleInput::try_new(
        "runtime-signal-frontier.lfre",
        source.as_bytes(),
        None,
    )
    .expect("signal frontier input");
    let policy_id = laneflow_compiler::derive_canonical_stable_id_v1(
        EntityKind::RightOfWayPolicySet,
        "city/runtime-signal-frontier",
        "policy",
    )
    .expect("policy identity");
    let edge_ids = ["entry", "internal", "exit"].map(|key| {
        laneflow_compiler::derive_canonical_stable_id_v1(
            EntityKind::LaneEdge,
            "city/runtime-signal-frontier",
            key,
        )
        .expect("edge identity")
    });
    let mut unit = CompilationUnitBuilder::new(limits);
    unit.add_road_editing_module(input)
        .expect("signal frontier admission");
    let output = Compiler::new()
        .compile(unit.build().expect("signal frontier unit"))
        .unwrap_or_else(|bundle| {
            panic!(
                "signal frontier diagnostics: {:?}",
                bundle
                    .diagnostics()
                    .iter()
                    .map(|diagnostic| (diagnostic.code(), diagnostic.payload()))
                    .collect::<Vec<_>>()
            )
        });
    let provenance =
        PortableEmissionProvenance::try_new("runtime-signal-frontier-v1").expect("provenance");
    let candidate = emit_portable_candidate(
        &output,
        &provenance,
        FormatLimits::HARD,
        PortableDiffBase::Genesis,
    )
    .expect("signal frontier candidate");
    let checked = check_post_emission_bundle(
        candidate.canonical_artifact().bytes(),
        candidate.source_map().bytes(),
        candidate.semantic_diff().bytes(),
        candidate.expected_semantic_diff_base(),
        FormatLimits::HARD,
    )
    .expect("signal frontier bundle");
    let revision = build_shared_network_revision(
        checked.canonical_network_input(),
        SharedNetworkBuildOptions::new(
            SpatialBuildOption::Omit,
            SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
        ),
    )
    .expect("signal frontier revision");
    let origin = *revision.canonical_origin();
    let mut world = TrafficWorld::install(crate::WorldInstallInput {
        revision: std::sync::Arc::clone(&revision),
        config: WorldConfig::try_new(crate::WorldConfigInput {
            vehicle_capacity: 4,
            route_capacity: 4,
            route_edge_occurrence_capacity: 64,
            route_conflict_occurrence_capacity: 16,
            fixed_delta_time_ms: 100,
        })
        .expect("有效的交通配置"),
        execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
        source: crate::CommittedNetworkSource::Published {
            reference: crate::PublishedLfcaReference::new(
                "fixture://signal-frontier",
                origin.canonical_artifact_digest(),
                origin.canonical_artifact_byte_length(),
                origin.network_revision(),
            )
            .expect("signal frontier source"),
        },
        world_id: crate::WorldId::new(740),
        policy_selection: WorldPolicySelection::Pinned(crate::PolicyPin {
            policy: RightOfWayPolicySetId::from_untyped(policy_id),
        }),
    })
    .expect("signal frontier world");
    let edges = edge_ids
        .into_iter()
        .map(|stable| {
            revision
                .identity()
                .ordinal(LaneEdgeId::from_untyped(stable))
                .expect("edge ordinal")
        })
        .collect::<Vec<_>>();
    let route = world
        .register_route(RouteRegisterInput::new(edges))
        .expect("signal frontier route");
    (world, route)
}

fn compile_conflict_cutover_test_pair(
    target_insert_preceding_passage: bool,
    target_change_stable_passage_exit: bool,
) -> (
    Arc<SharedNetworkRevision>,
    Arc<SharedNetworkRevision>,
    Vec<u8>,
    SemanticDiffOriginBinding,
) {
    compile_conflict_modules(
        "runtime-live-conflict-cutover.lfre",
        conflict_cutover_test_module(false, false, false, false),
        conflict_cutover_test_module(
            target_insert_preceding_passage,
            target_change_stable_passage_exit,
            false,
            false,
        ),
    )
}

pub(crate) fn compile_conflict_modules(
    document: &str,
    base_module: lfre::RoadEditingSourceModule,
    target_module: lfre::RoadEditingSourceModule,
) -> (
    Arc<SharedNetworkRevision>,
    Arc<SharedNetworkRevision>,
    Vec<u8>,
    SemanticDiffOriginBinding,
) {
    let compile = |module| {
        let limits = CompileProfile::single_network_10k_stable_entities();
        let source = lfre::RoadEditingSourceWriter::new(&limits)
            .write(module)
            .expect("Road Editing source");
        let input = lfre::RoadEditingModuleInput::try_new(document, source.as_bytes(), None)
            .expect("Road Editing module input");
        let mut unit = CompilationUnitBuilder::new(limits);
        unit.add_road_editing_module(input)
            .expect("Road Editing admission");
        Compiler::new()
            .compile(unit.build().expect("compilation unit"))
            .unwrap_or_else(|bundle| {
                panic!(
                    "compile diagnostics: {:?}",
                    bundle
                        .diagnostics()
                        .iter()
                        .map(|diagnostic| (diagnostic.code(), diagnostic.payload()))
                        .collect::<Vec<_>>()
                )
            })
    };
    let base_output = compile(base_module);
    let target_output = compile(target_module);
    let provenance = PortableEmissionProvenance::try_new("runtime-live-conflict-cutover-v1")
        .expect("portable provenance");
    let base_candidate = emit_portable_candidate(
        &base_output,
        &provenance,
        FormatLimits::HARD,
        PortableDiffBase::Genesis,
    )
    .expect("base portable candidate");
    let base_values = preflight_object_values(
        base_candidate.canonical_artifact().bytes(),
        PortableObjectKind::CanonicalArtifact,
        FormatLimits::HARD,
    )
    .expect("base artifact values");
    let target_candidate = emit_portable_candidate(
        &target_output,
        &provenance,
        FormatLimits::HARD,
        PortableDiffBase::Artifact(base_values),
    )
    .expect("target portable candidate");
    let base_checked = check_post_emission_bundle(
        base_candidate.canonical_artifact().bytes(),
        base_candidate.source_map().bytes(),
        base_candidate.semantic_diff().bytes(),
        base_candidate.expected_semantic_diff_base(),
        FormatLimits::HARD,
    )
    .expect("base bundle");
    let target_checked = check_post_emission_bundle(
        target_candidate.canonical_artifact().bytes(),
        target_candidate.source_map().bytes(),
        target_candidate.semantic_diff().bytes(),
        target_candidate.expected_semantic_diff_base(),
        FormatLimits::HARD,
    )
    .expect("target bundle");
    let options = || {
        SharedNetworkBuildOptions::new(
            SpatialBuildOption::RetainAvailable,
            SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
        )
    };
    let base = build_shared_network_revision(base_checked.canonical_network_input(), options())
        .expect("base revision");
    let target = build_shared_network_revision(target_checked.canonical_network_input(), options())
        .expect("target revision");
    let semantic_diff = target_candidate.semantic_diff().bytes().to_vec();
    let binding = SemanticDiffOriginBinding::new(
        SEMANTIC_DIFF_FORMAT_VERSION,
        target_candidate.semantic_diff().digest(),
        target_candidate.semantic_diff().byte_length(),
    );
    (base, target, semantic_diff, binding)
}

fn install_conflict_revision(revision: Arc<SharedNetworkRevision>) -> TrafficWorld {
    let origin = *revision.canonical_origin();
    TrafficWorld::install(crate::WorldInstallInput {
        revision: Arc::clone(&revision),
        config: WorldConfig::try_new(crate::WorldConfigInput {
            vehicle_capacity: 4,
            route_capacity: 4,
            route_edge_occurrence_capacity: 64,
            route_conflict_occurrence_capacity: 8,
            fixed_delta_time_ms: 100,
        })
        .expect("有效的交通配置"),
        execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
        source: crate::admin::cutover::tests::transaction_tests::source_for(
            origin,
            "fixture://live-conflict-cutover-base",
        ),
        world_id: crate::WorldId::new(284),
        policy_selection: crate::WorldPolicySelection::Pinned(crate::PolicyPin {
            policy: revision
                .identity()
                .stable_id(laneflow_static_contract::RightOfWayPolicySetOrdinal::from_raw(0))
                .expect("fixture policy"),
        }),
    })
    .expect("install live Conflict world")
}

fn live_conflict_cutover_world(
    revision: Arc<SharedNetworkRevision>,
) -> (TrafficWorld, VehicleHandle) {
    let mut world = install_conflict_revision(Arc::clone(&revision));
    let stream = revision
        .conflict()
        .participant_stream(ParticipantStreamOrdinal::from_raw(0))
        .expect("participant stream");
    let route = world
        .register_route(RouteRegisterInput::new(
            revision
                .traffic()
                .maneuvers()
                .maneuver_path(stream.maneuver_path())
                .expect("maneuver path")
                .edges()
                .to_vec(),
        ))
        .expect("conflict route");
    let vehicle = world
        .state
        .restore_unparked_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 0, 0)
                .with_open_entrance(),
            0,
            VehicleStatus::Active,
            None,
            None,
            crate::kernel::world::RestoreAdmission {
                conflict_authority: true,
                ..Default::default()
            },
        )
        .expect("reservation vehicle");
    install_conflict_reservation(&mut world, route, vehicle);
    (world, vehicle)
}

fn revision(bytes: &[u8]) -> Arc<SharedNetworkRevision> {
    let input = check_canonical_network_input(bytes, FormatLimits::HARD)
        .expect("checked canonical network input");
    build_shared_network_revision(
        input,
        SharedNetworkBuildOptions::new(
            SpatialBuildOption::Omit,
            SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
        ),
    )
    .expect("shared network revision")
}

#[derive(Clone, Copy)]
pub(crate) enum ParkingRevisionShape {
    Facility {
        capacity: u32,
        entry_progress_m: f64,
    },
    Missing,
    WrongKind,
}

pub(crate) fn compiled_parking_revision(shape: ParkingRevisionShape) -> Arc<SharedNetworkRevision> {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let digest_byte = match shape {
        ParkingRevisionShape::Facility { capacity, .. } => {
            u8::try_from(capacity.min(250)).expect("clamped")
        }
        ParkingRevisionShape::Missing => 251,
        ParkingRevisionShape::WrongKind => 252,
    };
    let header = SourceModuleHeader::new(
        SourceModuleHeaderInput {
            vehicle_design: laneflow_compiler::road_editing::NetworkVehicleDesign::PASSENGER,
            authoring_namespace_id: "city/parking-cutover",
            source_document_key: "parking-cutover.document",
            generator_build_id: "git:0123456789abcdef",
            parameters_and_inputs_digest: [digest_byte; 32],
            frontend_options_digest: [0x54; 32],
            random_seed: Some(541),
            provenance: "repository:laneflow",
        },
        &limits,
    )
    .expect("parking source header");
    let mut module = SyntheticModuleBuilder::new(header, &limits).expect("parking module");
    module
        .add_participant_class(ParticipantClassInput {
            participant_class_key: "road-user",
            extends: None,
        })
        .expect("class")
        .add_vehicle_profile(VehicleProfileInput {
            geometry: laneflow_synth_generator::PASSENGER_CAR_GEOMETRY,
            vehicle_profile_key: "car",
            participant_class: ParticipantClassReference::local("road-user"),
            iidm: IidmVehicleProfileInput {
                length_meters: 4.5,
                desired_speed_meters_per_second: 13.75,
                min_gap_meters: 2.0,
                time_headway_seconds: 1.4,
                max_acceleration_meters_per_second_squared: 1.8,
                comfortable_deceleration_meters_per_second_squared: 2.0,
                emergency_deceleration_meters_per_second_squared: 4.5,
            },
        })
        .expect("profile")
        .add_lane_edge(LaneEdgeInput {
            lane_edge_key: "edge",
            length_meters: 100.0,
            speed_limit_meters_per_second: 15.0,
            successors: &[],
        })
        .expect("edge");
    match shape {
        ParkingRevisionShape::Facility {
            capacity,
            entry_progress_m,
        } => {
            let entries = [ParkingLaneAnchorInput {
                lane_edge: LaneEdgeReference::local("edge"),
                progress_meters: entry_progress_m,
            }];
            let exits = [ParkingLaneAnchorInput {
                lane_edge: LaneEdgeReference::local("edge"),
                progress_meters: 80.0,
            }];
            module
                .add_parking_facility(ParkingFacilityInput {
                    parking_facility_key: "facility",
                    virtual_capacity: capacity,
                    virtual_entries: &entries,
                    virtual_exits: &exits,
                })
                .expect("facility");
        }
        ParkingRevisionShape::Missing => {}
        ParkingRevisionShape::WrongKind => {
            module
                .add_parking_space(ParkingSpaceInput {
                    parking_space_key: "facility",
                    parking_facility: None,
                    entry: ParkingLaneAnchorInput {
                        lane_edge: LaneEdgeReference::local("edge"),
                        progress_meters: 20.0,
                    },
                    exit: ParkingLaneAnchorInput {
                        lane_edge: LaneEdgeReference::local("edge"),
                        progress_meters: 80.0,
                    },
                    geometry: ParkingSpaceGeometryInput {
                        lateral_offset_meters: -3.0,
                        heading_offset_radians: 0.0,
                        length_meters: 5.5,
                        width_meters: 2.6,
                    },
                })
                .expect("wrong-kind space");
        }
    }

    let mut unit = CompilationUnitBuilder::new(limits);
    unit.add_synthetic_module(module.finish().expect("finished parking module"))
        .expect("parking compilation module");
    let output = Compiler::new()
        .compile(unit.build().expect("parking compilation unit"))
        .expect("compiled parking revision");
    let provenance =
        PortableEmissionProvenance::try_new("parking-cutover-v1").expect("parking provenance");
    let candidate = emit_portable_candidate(
        &output,
        &provenance,
        FormatLimits::HARD,
        PortableDiffBase::Genesis,
    )
    .expect("parking candidate");
    let checked = check_post_emission_bundle(
        candidate.canonical_artifact().bytes(),
        candidate.source_map().bytes(),
        candidate.semantic_diff().bytes(),
        candidate.expected_semantic_diff_base(),
        FormatLimits::HARD,
    )
    .expect("checked parking bundle");
    build_shared_network_revision(
        checked.canonical_network_input(),
        SharedNetworkBuildOptions::new(
            SpatialBuildOption::Omit,
            SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
        ),
    )
    .expect("parking shared revision")
}

fn source_for(origin: CanonicalNetworkOrigin, key: &str) -> CommittedNetworkSource {
    CommittedNetworkSource::Published {
        reference: crate::PublishedLfcaReference::new(
            key,
            origin.canonical_artifact_digest(),
            origin.canonical_artifact_byte_length(),
            origin.network_revision(),
        )
        .expect("non-empty key"),
    }
}

fn lfsd_binding(bytes: &[u8]) -> SemanticDiffOriginBinding {
    let digest: [u8; 32] = sha2::Sha256::digest(bytes).into();
    SemanticDiffOriginBinding::new(
        SEMANTIC_DIFF_FORMAT_VERSION,
        Sha256Digest::from_bytes(digest),
        ExactByteLength::new(u64::try_from(bytes.len()).expect("fixture length fits u64")),
    )
}

fn cross_revision_descriptor(
    base_origin: CanonicalNetworkOrigin,
    target_origin: CanonicalNetworkOrigin,
    binding: SemanticDiffOriginBinding,
) -> NetworkRevisionCutoverDescriptor {
    NetworkRevisionCutoverDescriptor::new(
        LfcaOriginBinding::from_canonical_origin(base_origin),
        LfcaOriginBinding::from_canonical_origin(target_origin),
        Some(binding),
        MigrationPolicyKind::CrossRevisionDirect,
        WorldBinding::new(crate::WorldId::new(0), WorldGeneration::INITIAL, 0, 0),
    )
}

const FULL_SPATIAL_LFCA: &[u8] = include_bytes!(
    "../../../../laneflow-compiler/tests/fixtures/portable/lfca-world-policies/full-spatial.lfca"
);

fn installed_world(bytes: &[u8], key: &str) -> TrafficWorld {
    let revision = revision(bytes);
    let origin = *revision.canonical_origin();
    TrafficWorld::install(crate::WorldInstallInput {
        revision: std::sync::Arc::clone(&revision),
        config: WorldConfig::try_new(crate::WorldConfigInput {
            vehicle_capacity: 8,
            route_capacity: 4,
            route_edge_occurrence_capacity: 1_024,
            route_conflict_occurrence_capacity: 1_024,
            fixed_delta_time_ms: 100,
        })
        .expect("有效的交通配置"),
        execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
        source: source_for(origin, key),
        world_id: crate::WorldId::new(0),
        policy_selection: crate::test_policy::selection(&revision),
    })
    .expect("install")
}

fn entry_exit(world: &TrafficWorld) -> (LaneEdgeOrdinal, LaneEdgeOrdinal) {
    let traffic = world.traffic();
    for raw in 0..traffic.lane_edge_count() {
        let edge = LaneEdgeOrdinal::from_raw(raw);
        if let Some(successor) = traffic
            .successors(edge)
            .and_then(|items| items.first().copied())
        {
            return (edge, successor);
        }
    }
    panic!("fixture exposes a connected edge pair");
}

fn unmappable_edge(world: &TrafficWorld, rebinding: &CrossRevisionRebinding) -> LaneEdgeOrdinal {
    for raw in 0..world.traffic().lane_edge_count() {
        let edge = LaneEdgeOrdinal::from_raw(raw);
        if rebinding.lane_edge(edge).is_none() {
            return edge;
        }
    }
    panic!("fixture exposes an unmappable edge");
}

fn parking_spaces(
    world: &TrafficWorld,
    rebinding: &CrossRevisionRebinding,
) -> (ParkingSpaceOrdinal, ParkingSpaceOrdinal) {
    let count = world
        .traffic()
        .entity_counts()
        .count(EntityKind::ParkingSpace);
    let mut retained = None;
    let mut removed = None;
    for raw in 0..count {
        let space = ParkingSpaceOrdinal::from_raw(raw);
        if rebinding.parking_space(space).is_none() {
            removed = Some(space);
        } else {
            retained = Some(space);
        }
    }
    (
        retained.expect("retained space"),
        removed.expect("removed space"),
    )
}

fn stable_edge(world: &WorldState, edge: LaneEdgeOrdinal) -> StableId128 {
    *world
        .binding
        .revision
        .identity()
        .stable_id(edge)
        .expect("edge ordinal resolves")
        .as_untyped()
}

fn stable_space(world: &WorldState, space: ParkingSpaceOrdinal) -> StableId128 {
    *world
        .binding
        .revision
        .identity()
        .stable_id(space)
        .expect("space ordinal resolves")
        .as_untyped()
}

fn stable_profile(world: &WorldState, profile: VehicleProfileOrdinal) -> StableId128 {
    *world
        .binding
        .revision
        .identity()
        .stable_id(profile)
        .expect("profile ordinal resolves")
        .as_untyped()
}

fn stable_pose_batch(world: &WorldState) -> Vec<(VehicleHandle, (StableId128, u32))> {
    world
        .committed_pose_sources()
        .collect::<Vec<_>>()
        .as_slice()
        .iter()
        .map(|(handle, source)| match source {
            PoseSource::Lane { edge, progress_mm } => {
                (*handle, (stable_edge(world, *edge), *progress_mm))
            }
            PoseSource::Parking { space } => (*handle, (stable_space(world, *space), 0)),
        })
        .collect()
}

fn spawn_on(
    world: &mut TrafficWorld,
    route: crate::RouteHandle,
    progress: u32,
    speed: u32,
) -> VehicleHandle {
    let edge = world.route_edges(route).expect("route")[0];
    let length = world.traffic().lane_lengths_millimetres()[edge.index()];
    let progress = if progress < 4_500 && length >= 4_500 {
        4_500
    } else {
        progress
    };
    world
        .spawn_vehicle(
            VehicleSpawnInput::new(
                VehicleProfileOrdinal::from_raw(0),
                route,
                0,
                progress,
                speed,
            )
            .with_open_entrance(),
        )
        .expect("spawn")
}

fn expect_migration_error(
    world: &TrafficWorld,
    target_revision: Arc<SharedNetworkRevision>,
    rebinding: &CrossRevisionRebinding,
) -> CutoverError {
    let target_origin = *target_revision.canonical_origin();
    match migrate_structural_clone(
        &world.state,
        target_revision,
        source_for(target_origin, "fixture://expect-error"),
        rebinding,
    ) {
        Err(error) => error,
        Ok(_) => panic!("expected migration to fail closed"),
    }
}

/// 构造停车切换测试世界：一辆虚拟池预约车辆加一辆虚拟池占用停放车辆。
pub(crate) fn virtual_parking_cutover_world() -> (TrafficWorld, VehicleHandle, VehicleHandle) {
    let revision = compiled_parking_revision(ParkingRevisionShape::Facility {
        capacity: 3,
        entry_progress_m: 20.0,
    });
    let origin = *revision.canonical_origin();
    let mut world = TrafficWorld::install(crate::WorldInstallInput {
        revision: std::sync::Arc::clone(&revision),
        config: WorldConfig::try_new(crate::WorldConfigInput {
            vehicle_capacity: 8,
            route_capacity: 4,
            route_edge_occurrence_capacity: 1_024,
            route_conflict_occurrence_capacity: 1_024,
            fixed_delta_time_ms: 100,
        })
        .expect("有效的交通配置"),
        execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
        source: source_for(origin, "fixture://parking-cutover-base"),
        world_id: crate::WorldId::new(0),
        policy_selection: crate::test_policy::selection(&revision),
    })
    .expect("parking cutover install");
    let route = world
        .register_route(RouteRegisterInput::new(vec![LaneEdgeOrdinal::from_raw(0)]))
        .expect("parking route");
    let reserved = world
        .spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 0, 0)
                .with_open_entrance(),
        )
        .expect("reserved vehicle");
    world
        .reserve_parking(
            reserved,
            ReserveParkingTarget::VirtualPool {
                facility: laneflow_static_contract::ParkingFacilityOrdinal::from_raw(0),
                entry_anchor: VirtualEntryAnchorSelector::from_raw(0),
                entry_route_occurrence: 0,
            },
        )
        .expect("virtual reservation");
    let occupied = world
        .spawn_parked_vehicle(
            ParkedVehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 0),
            ParkingTarget::VirtualPool(laneflow_static_contract::ParkingFacilityOrdinal::from_raw(
                0,
            )),
        )
        .expect("virtual occupancy")
        .vehicle;
    (world, reserved, occupied)
}
