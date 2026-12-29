//! 独立重放 LFRE → 编译 → 发射及读回 → 共享修订。只有借道附加依据由测试工具提供。

use laneflow_compiler::road_editing::{RoadEditingDeclaration as D, *};
use laneflow_compiler::{
    CompilationUnitBuilder, CompileProfile, Compiler, GeometryAccuracyProfile,
    GeometryDirectionProfile, PortableDiffBase, PortableEmissionProvenance,
    emit_portable_candidate,
};
use laneflow_format::{FormatLimits, check_canonical_network_input};

use crate::{
    SharedNetworkBuildLimits, SharedNetworkBuildOptions, SharedNetworkRevision, SpatialBuildOption,
    build_shared_network_revision,
};

pub(super) const TOOL: &str = "test-sweep-v1";
const DOC: &str = "borrowed-turn.document";

/// A、B 垂直相交，同路口的 C 在远处，不登记参与者流和冲突区。
pub(super) fn source(speed: f64) -> OwnedRoadEditingSourceBuffer {
    let profile = CompileProfile::single_network_10k_stable_entities();
    let header = RoadEditingModuleHeader::try_new(
        NetworkVehicleDesign::PASSENGER,
        "city/turn",
        DOC,
        vec![],
        RoadEditingProvenance::direct("isolated turn contract").unwrap(),
    )
    .unwrap()
    .with_passage_proof(PassageProof::pending(TOOL, 1).unwrap());
    let mut b = RoadEditingSourceModuleBuilder::new(
        header,
        GeometryAccuracyProfile::Balanced5Cm,
        GeometryDirectionProfile::Balanced2Deg,
        &profile,
    )
    .unwrap();
    let frame = CanonicalFrameReference::local("frame").unwrap();
    let junction = JunctionReference::local("j").unwrap();
    let zone = ConflictZoneReference::owner_scoped(vec!["j".into()], "z").unwrap();
    let mut boundary = vec![];
    let mut interior = vec![];
    b.add_declaration(D::CanonicalFrame(
        CanonicalFrameInput::try_new("frame").unwrap(),
    ))
    .unwrap();
    let edge = |key: &str| LaneEdgeReference::local(key).unwrap();
    for name in ["a", "b", "c"] {
        let point = |s| {
            match name {
                "a" => RoadEditingPoint3::try_new(s, 0., 0.),
                "b" => RoadEditingPoint3::try_new(0., 0., s),
                _ => RoadEditingPoint3::try_new(90., 0., s),
            }
            .unwrap()
        };
        let curve = |from, to| {
            RoadEditingCurveProgram::try_new(
                point(from),
                vec![RoadEditingCurveSegment::line(point(to))],
            )
            .unwrap()
        };
        let entry = format!("in-{name}");
        let exit = format!("out-{name}");
        let before = format!("before-{name}");
        let after = format!("after-{name}");
        // 出口只有两米，最长的车头可能在下一条边才完成回正。
        for (key, start, end, successors) in [
            (&before, -80., -50., vec![edge(&entry)]),
            (&entry, -50., -20., vec![]),
            (&exit, 20., 22., vec![edge(&after)]),
            (&after, 22., 50., vec![]),
        ] {
            let section = RoadSectionReference::owner_scoped(vec![key.clone()], "section").unwrap();
            let lane =
                AuthoringLaneReference::owner_scoped(vec![key.clone(), "section".into()], "lane")
                    .unwrap();
            b.add_alignment(
                RoadAlignmentInput::try_new(key, frame.clone(), curve(start, end)).unwrap(),
            )
            .unwrap();
            b.add_declaration(D::RoadCorridor(
                RoadCorridorInput::try_new(
                    key,
                    RoadAlignmentReference::try_new(key).unwrap(),
                    0.,
                    RoadEditingStationEnd::AlignmentEnd,
                    section.clone(),
                    lane.clone(),
                    vec![RoadEditingCorridorElement::RoadSection(section.clone())],
                )
                .unwrap(),
            ))
            .unwrap();
            b.add_declaration(D::RoadSection(
                RoadSectionInput::try_new(
                    "section",
                    "motorLane",
                    vec![lane],
                    RoadCorridorReference::local(key).unwrap(),
                )
                .unwrap(),
            ))
            .unwrap();
            b.add_declaration(D::AuthoringLane(
                AuthoringLaneInput::try_new(
                    "lane",
                    edge(key),
                    RoadEditingLaneDirection::Forward,
                    LinearWidthProfile::try_new(3.5, 3.5).unwrap(),
                    None,
                    section,
                )
                .unwrap(),
            ))
            .unwrap();
            let limit = if key == &entry { speed + 1. } else { speed };
            b.add_declaration(D::LaneEdge(
                LaneEdgeInput::try_new(key, limit, successors, None).unwrap(),
            ))
            .unwrap();
            if key == &entry || key == &exit {
                boundary.push(edge(key));
            }
        }
        interior.push(edge(name));
        b.add_declaration(D::LaneEdge(
            LaneEdgeInput::try_new(name, speed, vec![], Some(curve(-20., 20.))).unwrap(),
        ))
        .unwrap();
        let movement = MovementReference::owner_scoped(vec!["j".into()], name).unwrap();
        let path =
            ManeuverPathReference::owner_scoped(vec!["j".into(), name.into()], "path").unwrap();
        let gate = ManeuverGateReference::owner_scoped(
            vec!["j".into(), name.into(), "path".into()],
            "gate",
        )
        .unwrap();
        b.add_declaration(D::Movement(
            MovementInput::try_new(name, junction.clone(), &entry, &exit).unwrap(),
        ))
        .unwrap();
        b.add_declaration(D::ManeuverPath(
            ManeuverPathInput::try_new(
                "path",
                movement,
                edge(&entry),
                vec![edge(name)],
                edge(&exit),
            )
            .unwrap(),
        ))
        .unwrap();
        b.add_declaration(D::StopLine(
            StopLineInput::try_new(name, edge(&entry)).unwrap(),
        ))
        .unwrap();
        b.add_declaration(D::ManeuverGate(
            ManeuverGateInput::try_new(
                "gate",
                path.clone(),
                0,
                StopLineReference::local(name).unwrap(),
                RoadEditingSignalControl::None,
            )
            .unwrap(),
        ))
        .unwrap();
        if name != "c" {
            let coverage = PassageCoverage {
                origin: PassageOrigin::Tool,
                ..NetworkVehicleDesign::PASSENGER.author_coverage()
            };
            b.add_declaration(D::ParticipantStream(
                ParticipantStreamInput::try_new(
                    name,
                    junction.clone(),
                    path,
                    vec![ConflictPassageInput::new(
                        coverage,
                        zone.clone(),
                        PathAnchorInput::gate(gate),
                        PathAnchorInput::edge_boundary(2),
                    )],
                )
                .unwrap(),
            ))
            .unwrap();
        }
    }
    b.add_declaration(D::Junction(
        JunctionInput::try_new("j", boundary, interior).unwrap(),
    ))
    .unwrap();
    b.add_declaration(D::ConflictZone(
        ConflictZoneInput::try_new("z", junction).unwrap(),
    ))
    .unwrap();
    b.add_conflict_zone_region(
        ConflictZoneRegionInput::try_new(
            zone,
            frame,
            -1.,
            1.,
            [(-5., -5.), (5., -5.), (5., 5.), (-5., 5.)]
                .into_iter()
                .map(|(x, z)| RoadEditingPoint2::try_new(x, z).unwrap())
                .collect(),
        )
        .unwrap(),
    )
    .unwrap();
    let mut source = RoadEditingSourceWriter::new(&profile)
        .write(b.finish().unwrap())
        .unwrap();
    source.bind_verified_passages(DOC, &profile).unwrap();
    source
}

pub(super) fn replay(bytes: &[u8]) -> SharedNetworkRevision {
    let mut unit =
        CompilationUnitBuilder::new(CompileProfile::single_network_10k_stable_entities());
    unit.add_road_editing_module(RoadEditingModuleInput::try_new(DOC, bytes, None).unwrap())
        .unwrap();
    let output = Compiler::new().compile(unit.build().unwrap()).unwrap();
    let emitted = emit_portable_candidate(
        &output,
        &PortableEmissionProvenance::try_new("test-isolated-turn").unwrap(),
        FormatLimits::HARD,
        PortableDiffBase::Genesis,
    )
    .unwrap();
    let input =
        check_canonical_network_input(emitted.canonical_artifact().bytes(), FormatLimits::HARD)
            .unwrap();
    let options = SharedNetworkBuildOptions::new(
        SpatialBuildOption::RetainAvailable,
        SharedNetworkBuildLimits::new(64 * 1024 * 1024, 16 * 1024 * 1024),
    );
    let root = build_shared_network_revision(input, options).unwrap();
    std::sync::Arc::into_inner(root).unwrap()
}
