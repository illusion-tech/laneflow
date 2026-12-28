#[path = "cross_section_geometry.rs"]
mod geometry;
#[path = "cross_section_road.rs"]
mod road;
#[path = "cross_section_scene.rs"]
mod scene;
#[path = "street/surface.rs"]
#[allow(dead_code)]
mod surface;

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
    let [(_, left), (_, median), (_, right)] = &display.strips[..] else {
        panic!("two lanes and one median")
    };
    assert!(!median.positions.is_empty());
    let lanes = [&left.positions, &right.positions];
    let is_shared = |p| lanes.iter().any(|lane| lane.contains(p));
    assert!(median.positions.iter().all(is_shared));
}

/// 仓库内由 C++ 写出的 LFRE 夹具：带路缘、护栏和车道间隔的一小段弯道。
fn fixture() -> std::sync::Arc<laneflow_static_network::SharedNetworkRevision> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../laneflow-compiler/tests/fixtures/lfre-crosslang/cpp_writer_complete.lfre");
    scene::from_lfre("roads/crosslang-writer", &std::fs::read(path).unwrap()).unwrap()
}

/// 示例自带的路：剖线在每个站位都立在每条带的边界上，分隔带由窄变宽，护栏全在绿化带里。
#[test]
fn the_built_in_road_shows_every_strip_and_boundary_at_every_station() {
    let root = road::revision().unwrap();
    let surface = scene::bind(&root, 0, 0).unwrap();
    let display = geometry::build(&surface).unwrap();
    assert_eq!(display.strips.len(), 8);
    let end = surface.spans().last().unwrap().stations_mm[1].0;
    let median = surface.strips().nth(3).unwrap();
    let width = |s| surface.offsets_m(median, s).map(|[l, r]| l - r).unwrap();
    assert!((width(0) - 0.8).abs() < 0.002 && (width(end) - 4.0).abs() < 0.002);
    let verge = surface.strips().nth(6).unwrap();
    assert!(matches!(verge, RoadStrip::Facility(_)));
    for s in [0, end / 3, end / 2, end] {
        let cut = geometry::cut(&surface, s).unwrap();
        let frame = surface.sample(s).unwrap();
        for strip in surface.strips() {
            for side in surface.offsets_m(strip, s).unwrap() {
                let top = Vec3::from_array(frame.offset(side, 1.8).map(|v| v as f32));
                assert!(cut.positions.iter().any(|p| p.distance(top) < 0.13));
            }
        }
    }
    for rail in surface
        .boundaries()
        .filter(|b| b.local_key().starts_with("rail"))
    {
        let s = rail.stations_mm[0];
        let [left, right] = surface.offsets_m(verge, s).unwrap();
        let seam = surface.boundary_offset_m(rail, s).unwrap();
        assert!(left >= seam - 1e-9 && seam - 0.72 > right);
    }
}

#[test]
fn compiled_bend_renders_the_checked_surface_and_finite_rail_in_its_frame() {
    let root = fixture();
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
    assert!(!display.paint.positions.is_empty());
    assert_eq!(display.strips.len(), 2);
    let solid = [&display.kerbs, &display.rails];
    for part in solid {
        assert!(!part.positions.is_empty());
        assert!(part.positions.iter().all(|p| p.is_finite()));
    }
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
                    .rails
                    .positions
                    .iter()
                    .any(|p| p.distance(end + Vec3::Y * height) < 0.001)
            );
        }
    }
    assert!(surface.boundary_offset_m(rail, s + 1).is_none());
    let other = fixture();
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
