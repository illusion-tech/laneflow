#[path = "cross_section_geometry.rs"]
mod geometry;
#[path = "cross_section_scene.rs"]
mod scene;

use bevy_math::Vec3;
use laneflow_bevy::{LaneFlowRoadSurface, RoadStrip};
use laneflow_static_contract::{CanonicalFrameOrdinal, NetworkRevisionId, Sha256Digest};

#[test]
fn taper_keeps_the_lane_and_facility_edges_coincident_including_the_zero_width_tip() {
    use RoadEditingDeclaration as D;
    use laneflow_compiler::{
        CompileProfile, GeometryAccuracyProfile, GeometryDirectionProfile, road_editing::*,
    };
    let profile = CompileProfile::single_network_10k_stable_entities();
    let header = RoadEditingModuleHeader::try_new(
        laneflow_compiler::road_editing::NetworkVehicleDesign::PASSENGER,
        "city",
        "median",
        vec![],
        RoadEditingProvenance::direct("display").unwrap(),
    )
    .unwrap();
    let mut builder = RoadEditingSourceModuleBuilder::new(
        header,
        GeometryAccuracyProfile::Fine2Cm,
        GeometryDirectionProfile::Smooth1Deg,
        &profile,
    )
    .unwrap();
    let line = RoadEditingCurveProgram::try_new(
        RoadEditingPoint3::try_new(0., 0., 0.).unwrap(),
        vec![RoadEditingCurveSegment::line(
            RoadEditingPoint3::try_new(0., 0., 10.).unwrap(),
        )],
    )
    .unwrap();
    builder
        .add_alignment(
            RoadAlignmentInput::try_new(
                "axis",
                CanonicalFrameReference::local("frame").unwrap(),
                line,
            )
            .unwrap(),
        )
        .unwrap();
    let mut add = |row| {
        builder.add_declaration(row).unwrap();
    };
    add(D::CanonicalFrame(
        CanonicalFrameInput::try_new("frame").unwrap(),
    ));
    let corridor = RoadCorridorReference::local("road").unwrap();
    let section = |s| RoadSectionReference::owner_scoped(vec!["road".into()], s).unwrap();
    let lane =
        |s: &str| AuthoringLaneReference::owner_scoped(vec!["road".into(), s.into()], s).unwrap();
    let band = FacilityBandReference::owner_scoped(vec!["road".into()], "median").unwrap();
    add(D::RoadCorridor(
        RoadCorridorInput::try_new(
            "road",
            RoadAlignmentReference::try_new("axis").unwrap(),
            0.,
            RoadEditingStationEnd::AlignmentEnd,
            section("A"),
            lane("A"),
            vec![
                RoadEditingCorridorElement::RoadSection(section("A")),
                RoadEditingCorridorElement::FacilityBand(band),
                RoadEditingCorridorElement::RoadSection(section("B")),
            ],
        )
        .unwrap()
        .with_cross_section(CrossSectionCoverage::Complete, vec![]),
    ));
    add(D::FacilityBand(
        FacilityBandInput::try_new(
            "median",
            "median",
            LinearWidthProfile::try_new(0., 0.5).unwrap(),
            corridor.clone(),
        )
        .unwrap(),
    ));
    for s in ["A", "B"] {
        add(D::RoadSection(
            RoadSectionInput::try_new(s, "motorLane", vec![lane(s)], corridor.clone()).unwrap(),
        ));
        add(D::AuthoringLane(
            AuthoringLaneInput::try_new(
                s,
                LaneEdgeReference::local(s).unwrap(),
                RoadEditingLaneDirection::Forward,
                LinearWidthProfile::try_new(3.5, 3.).unwrap(),
                None,
                section(s),
            )
            .unwrap()
            .with_wheel_support(Some(true)),
        ));
        add(D::LaneEdge(
            LaneEdgeInput::try_new(s, 10., vec![], None).unwrap(),
        ));
    }
    let bytes = RoadEditingSourceWriter::new(&profile)
        .write(builder.finish().unwrap())
        .unwrap();
    let root = scene::from_lfre("median", bytes.as_bytes()).unwrap();
    let surface = scene::bind(&root, 0, 0).unwrap();
    let strips = surface.strips().collect::<Vec<_>>();
    let [left, band, right] = strips[..] else {
        panic!("two lanes and one median")
    };
    assert!(matches!(band, RoadStrip::Facility(_)));
    for s in [0, 3_333, 5_000, 10_000] {
        let [a, b] = surface.offsets_m(band, s).unwrap();
        assert_eq!(surface.offsets_m(left, s).unwrap()[1], a);
        assert_eq!(surface.offsets_m(right, s).unwrap()[0], b);
        assert!((a - b - 0.5 * s as f64 / 10_000.).abs() < 1e-12);
    }
    let display = geometry::build(&surface).unwrap();
    assert!(!display.facilities.is_empty());
    assert!(display.facilities.iter().all(|p| display.lanes.contains(p)));
}

#[test]
fn compiled_bend_renders_the_checked_surface_and_finite_rail_in_its_frame() {
    let root = scene::revision(None).unwrap();
    let map = root.station_mapping();
    let rail = map
        .boundary_extents()
        .iter()
        .find(|b| b.local_key() == "rail")
        .unwrap();
    let corridor = rail.corridor;
    let frame = map.surface_spans(corridor)[0].frame;
    let surface = scene::bind(&root, corridor.index() as u32, frame.index() as u32).unwrap();
    assert!(
        LaneFlowRoadSurface::bind(
            &root,
            NetworkRevisionId::from_digest(Sha256Digest::ZERO),
            frame,
            corridor
        )
        .is_none()
    );
    assert!(
        LaneFlowRoadSurface::bind(
            &root,
            root.network_revision(),
            CanonicalFrameOrdinal::from_raw(u32::MAX),
            corridor
        )
        .is_none()
    );
    assert!(
        surface
            .sample(map.corridor_domain(corridor).unwrap().length_mm() + 1)
            .is_none()
    );
    let display = geometry::build(&surface).unwrap();
    assert!(!display.rules.is_empty());
    assert!(!display.lanes.is_empty());
    assert!(display.obstacles.iter().all(|p| p.is_finite()));
    // 已发布的高站位帽沿水平切向向低站位伸出 2 m，半径 0.15 m，顶高 0.85 m。
    let s = rail.stations_mm[1];
    let section = surface.sample(s).unwrap();
    let seam = surface.boundary_offset_m(rail, s).unwrap();
    let anchor = Vec3::from_array(section.offset(seam, 0.).map(|v| v as f32));
    let [x, z] = section.forward_xz;
    let forward = Vec3::new(x as f32, 0., z as f32);
    for end in [anchor + forward * 0.15, anchor - forward * 2.15] {
        for height in [0., 0.85] {
            assert!(
                display
                    .obstacles
                    .iter()
                    .any(|p| p.distance(end + Vec3::Y * height) < 0.001)
            );
        }
    }
    assert!(surface.boundary_offset_m(rail, s + 1).is_none());
    let other = scene::revision(None).unwrap();
    assert!(
        surface
            .boundary_offset_m(
                other
                    .station_mapping()
                    .boundary_extents()
                    .iter()
                    .find(|b| b.local_key() == "rail")
                    .unwrap(),
                s
            )
            .is_none()
    );
    let lanes: Vec<_> = surface
        .strips()
        .filter_map(|s| {
            if let RoadStrip::Lane(l) = s {
                Some(l)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(lanes.len(), 2);
    let rel = root.traffic().relations();
    assert_ne!(
        rel.authoring_edge_chain(lanes[0]).unwrap().len(),
        rel.authoring_edge_chain(lanes[1]).unwrap().len()
    );
    let road_len = map.corridor_domain(corridor).unwrap().length_mm();
    for lane in lanes {
        let foot = map.lane_footprint(lane).unwrap();
        for (s, expected) in [(0, foot.ends_mm[0]), (road_len, foot.ends_mm[1])] {
            assert_eq!(
                surface.offsets_m(RoadStrip::Lane(lane), s).unwrap(),
                expected.map(|v| f64::from(v) / 1000.)
            );
        }
    }
}
