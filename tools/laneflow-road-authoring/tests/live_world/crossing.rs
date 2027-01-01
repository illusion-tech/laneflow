//! 两条路径均在路口内部占用同一冲突区。入口和出口各有自己的连续路面。
use RoadEditingDeclaration as D;
use laneflow_compiler::{GateInterpretation, GateProhibition, RegulationIdentity, road_editing::*};

fn line(axis: usize, a: f64, b: f64) -> RoadEditingCurveProgram {
    let point = |s| {
        let [x, z] = if axis == 0 { [s, 0.] } else { [0., s] };
        RoadEditingPoint3::try_new(x + 120., 0., z).unwrap()
    };
    RoadEditingCurveProgram::try_new(point(a), vec![RoadEditingCurveSegment::line(point(b))])
        .unwrap()
}

fn road(
    module: &mut RoadEditingSourceModuleBuilder<'_>,
    key: &str,
    curve: RoadEditingCurveProgram,
    next: Vec<LaneEdgeReference>,
) {
    let section = RoadSectionReference::owner_scoped(vec![key.into()], "section").unwrap();
    let lane =
        AuthoringLaneReference::owner_scoped(vec![key.into(), "section".into()], "lane").unwrap();
    module
        .add_alignment(
            RoadAlignmentInput::try_new(
                key,
                CanonicalFrameReference::local("frame").unwrap(),
                curve,
            )
            .unwrap(),
        )
        .unwrap();
    let road = RoadCorridorInput::try_new(
        key,
        RoadAlignmentReference::try_new(key).unwrap(),
        0.,
        RoadEditingStationEnd::AlignmentEnd,
        section.clone(),
        lane.clone(),
        vec![RoadEditingCorridorElement::RoadSection(section.clone())],
    )
    .unwrap()
    .with_cross_section(CrossSectionCoverage::Complete, vec![]);
    for item in [
        D::RoadCorridor(road),
        D::RoadSection(
            RoadSectionInput::try_new(
                "section",
                "motorLane",
                vec![lane],
                RoadCorridorReference::local(key).unwrap(),
            )
            .unwrap(),
        ),
        D::AuthoringLane(
            AuthoringLaneInput::try_new(
                "lane",
                LaneEdgeReference::local(key).unwrap(),
                RoadEditingLaneDirection::Forward,
                LinearWidthProfile::try_new(8., 8.).unwrap(),
                None,
                section,
            )
            .unwrap()
            .with_wheel_support(Some(true)),
        ),
        D::LaneEdge(LaneEdgeInput::try_new(key, 13., next, None).unwrap()),
    ] {
        module.add_declaration(item).unwrap();
    }
}

pub(super) fn add(module: &mut RoadEditingSourceModuleBuilder<'_>) {
    let edge = |s: &str| LaneEdgeReference::local(s).unwrap();
    let junction = JunctionReference::local("crossing").unwrap();
    let zone = ConflictZoneReference::owner_scoped(vec!["crossing".into()], "center").unwrap();
    let mut gates = Vec::new();
    let mut streams = Vec::new();
    let mut approaches = Vec::new();
    let mut internals = Vec::new();
    for (axis, [key, entry, inner, exit]) in [
        ["east", "east-in", "east-mid", "east-out"],
        ["north", "north-in", "north-mid", "north-out"],
    ]
    .into_iter()
    .enumerate()
    {
        road(module, entry, line(axis, -60., 0.), vec![]);
        road(module, exit, line(axis, 13., 73.), vec![]);
        approaches.extend([edge(entry), edge(exit)]);
        internals.push(edge(inner));
        let movement = MovementReference::owner_scoped(vec!["crossing".into()], key).unwrap();
        let path =
            ManeuverPathReference::owner_scoped(vec!["crossing".into(), key.into()], "through")
                .unwrap();
        let gate = ManeuverGateReference::owner_scoped(
            vec!["crossing".into(), key.into(), "through".into()],
            key,
        )
        .unwrap();
        let passage = ConflictPassageInput::new(
            NetworkVehicleDesign::PASSENGER.author_coverage(),
            zone.clone(),
            PathAnchorInput::interior(1, 2.).unwrap(),
            PathAnchorInput::interior(1, 6.).unwrap(),
        );
        for item in [
            D::LaneEdge(
                LaneEdgeInput::try_new(inner, 13., vec![], Some(line(axis, 0., 13.))).unwrap(),
            ),
            D::Movement(MovementInput::try_new(key, junction.clone(), entry, exit).unwrap()),
            D::ManeuverPath(
                ManeuverPathInput::try_new(
                    "through",
                    movement,
                    edge(entry),
                    vec![edge(inner)],
                    edge(exit),
                )
                .unwrap(),
            ),
            D::StopLine(StopLineInput::try_new(key, edge(entry)).unwrap()),
            D::ManeuverGate(
                ManeuverGateInput::try_new(
                    key,
                    path.clone(),
                    0,
                    StopLineReference::local(key).unwrap(),
                    RoadEditingSignalControl::None,
                )
                .unwrap(),
            ),
            D::ParticipantStream(
                ParticipantStreamInput::try_new(key, junction.clone(), path, vec![passage])
                    .unwrap(),
            ),
        ] {
            module.add_declaration(item).unwrap();
        }
        gates.push(
            PolicyGateRuleInput::try_new(
                key,
                gate,
                None,
                GateInterpretation::Uncontrolled,
                GateProhibition::None,
                vec![],
            )
            .unwrap(),
        );
        streams.push(
            PolicyStreamRuleInput::try_new(
                key,
                ParticipantStreamReference::owner_scoped(vec!["crossing".into()], key).unwrap(),
                None,
                axis as i32,
                vec![],
                None,
                vec![],
            )
            .unwrap(),
        );
    }
    for item in [
        D::Junction(JunctionInput::try_new("crossing", approaches, internals).unwrap()),
        D::ConflictZone(ConflictZoneInput::try_new("center", junction).unwrap()),
        D::ParticipantClass(ParticipantClassInput::try_new("road-user").unwrap()),
        D::RightOfWayPolicySet(
            RightOfWayPolicySetInput::try_new(
                "policy",
                RegulationIdentity::try_new("engineering", "v1")
                    .unwrap()
                    .with_source("repository:example")
                    .unwrap(),
                vec![],
                vec![],
                streams,
                gates,
            )
            .unwrap(),
        ),
    ] {
        module.add_declaration(item).unwrap();
    }
    let polygon = [(119., -1.), (121., -1.), (121., 1.), (119., 1.)]
        .map(|(x, z)| RoadEditingPoint2::try_new(x, z).unwrap());
    module
        .add_conflict_zone_region(
            ConflictZoneRegionInput::try_new(
                zone,
                CanonicalFrameReference::local("frame").unwrap(),
                -1.,
                1.,
                polygon.into(),
            )
            .unwrap(),
        )
        .unwrap();
}

pub(super) fn loop_roads(module: &mut RoadEditingSourceModuleBuilder<'_>) {
    let quarter = std::f64::consts::FRAC_PI_2;
    let radius = 60. / quarter;
    for (key, next, x, z, tangent) in [
        ("a", "b", -1., 0., [0., 1.]),
        ("b", "c", 0., 1., [1., 0.]),
        ("c", "d", 1., 0., [0., -1.]),
        ("d", "a", 0., -1., [-1., 0.]),
    ] {
        let curve = RoadEditingCurveProgram::try_new_with_tangent(
            RoadEditingPoint3::try_new(120. + x * radius, 0., z * radius).unwrap(),
            vec![RoadEditingCurveSegment::circular_arc(60., radius, 0.).unwrap()],
            Some(tangent),
        )
        .unwrap();
        road(
            module,
            key,
            curve,
            vec![LaneEdgeReference::local(next).unwrap()],
        );
    }
}
