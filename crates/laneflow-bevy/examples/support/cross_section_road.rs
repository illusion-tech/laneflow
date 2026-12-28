//! 示例自带的一段路，启动时现编：双向四车道绕过一个弯，中央分隔带由窄变宽，弯道外侧有护栏。
//!
//! 横断面要在源头声明一次：有哪些车道和设施带、各多宽、边界上有什么。编译后随路网一起发布。
use std::{error::Error, sync::Arc};

use laneflow_compiler::{
    CompileProfile, DiagnosticBundle, GeometryAccuracyProfile, GeometryDirectionProfile,
    road_editing::*,
};
use laneflow_static_network::SharedNetworkRevision;

use BoundaryMemberInput::{AuthoringLane, FacilityBand, RoadSection};
use RoadEditingDeclaration as Declaration;

const ROAD: &str = "road";
/// 起点的直路、两段缓和曲线和圆弧的长度，和圆弧的半径（米）。
const STRAIGHT: f64 = 16.0;
const EASING: f64 = 24.0;
const BEND: f64 = 40.0;
const RADIUS: f64 = 120.0;
const LANE_WIDTH: f64 = 3.25;
/// 限速（米每秒）。这个示例没有车，但路网里的每条车道都要有。
const SPEED_LIMIT: f64 = 14.0;
/// 路缘的宽和高（米）。
const KERB: [f64; 2] = [0.2, 0.15];
/// 护栏一节多长、多少节、从哪里开始（米）。每节是直的，沿弯道一节接一节。
const RAIL: f64 = 4.0;
const RAILS: u32 = 18;
const RAIL_START: f64 = 16.0;
/// 从这里起不许变道，标线由虚变实（米）。
const NO_CHANGE: f64 = 60.0;

pub fn revision() -> Result<Arc<SharedNetworkRevision>, Box<dyn Error>> {
    let profile = CompileProfile::single_network_10k_stable_entities();
    let header = RoadEditingModuleHeader::try_new(
        NetworkVehicleDesign::PASSENGER,
        "bevy/road-cross-section",
        ROAD,
        vec![],
        RoadEditingProvenance::direct("example")?,
    )?;
    let mut module = RoadEditingSourceModuleBuilder::new(
        header,
        GeometryAccuracyProfile::Fine2Cm,
        GeometryDirectionProfile::Smooth1Deg,
        &profile,
    )?;
    module.add_alignment(RoadAlignmentInput::try_new(
        "axis",
        CanonicalFrameReference::local("frame")?,
        axis()?,
    )?)?;
    for declaration in declarations()? {
        module.add_declaration(declaration)?;
    }
    let source = RoadEditingSourceWriter::new(&profile).write(module.finish()?)?;
    super::scene::from_lfre(ROAD, source.as_bytes())
}

/// 道路的走向：直路经缓和曲线进入圆弧，再经缓和曲线转回直行。
fn axis() -> Result<RoadEditingCurveProgram, Box<dyn Error>> {
    let curve = 1.0 / RADIUS;
    Ok(RoadEditingCurveProgram::try_new(
        RoadEditingPoint3::try_new(0.0, 0.0, 0.0)?,
        vec![
            RoadEditingCurveSegment::line(RoadEditingPoint3::try_new(0.0, 0.0, STRAIGHT)?),
            RoadEditingCurveSegment::clothoid(EASING, 0.0, curve, 0.0)?,
            RoadEditingCurveSegment::circular_arc(BEND, RADIUS, 0.0)?,
            RoadEditingCurveSegment::clothoid(EASING, curve, 0.0, 0.0)?,
        ],
    )?)
}

/// 从左到右：人行道、对向车道、中央分隔带、同向车道、绿化带、人行道。
fn declarations() -> Result<Vec<Declaration>, Box<dyn Error>> {
    let [left_walk, median, verge, right_walk] = [
        band("left-walk")?,
        band("median")?,
        band("verge")?,
        band("right-walk")?,
    ];
    let [back, ahead] = [section("back")?, section("ahead")?];
    let [walk, against, middle, along, green] = [
        FacilityBand(left_walk.clone()),
        RoadSection(back.clone()),
        FacilityBand(median.clone()),
        RoadSection(ahead.clone()),
        FacilityBand(verge.clone()),
    ];
    let mut borders = vec![
        kerb([&walk, &against], [KERB[0], 0.0]),
        kerb([&against, &middle], [0.0, -KERB[0]]),
        kerb([&middle, &along], [KERB[0], 0.0]),
        kerb([&along, &green], [0.0, -KERB[0]]),
    ];
    borders.extend((0..RAILS).map(|index| rail([&along, &green], index)));
    let corridor = RoadCorridorInput::try_new(
        ROAD,
        RoadAlignmentReference::try_new("axis")?,
        0.0,
        RoadEditingStationEnd::AlignmentEnd,
        ahead.clone(),
        lane("ahead", "ahead-inner")?,
        vec![
            RoadEditingCorridorElement::FacilityBand(left_walk),
            RoadEditingCorridorElement::RoadSection(back),
            RoadEditingCorridorElement::FacilityBand(median),
            RoadEditingCorridorElement::RoadSection(ahead),
            RoadEditingCorridorElement::FacilityBand(verge),
            RoadEditingCorridorElement::FacilityBand(right_walk),
        ],
    )?
    .with_cross_section(CrossSectionCoverage::Complete, borders);
    let mut all = vec![
        Declaration::CanonicalFrame(CanonicalFrameInput::try_new("frame")?),
        Declaration::RoadCorridor(corridor),
    ];
    for (key, kind, [start, end]) in [
        ("left-walk", "sidewalk", [2.5, 2.5]),
        ("median", "median", [0.8, 4.0]),
        ("verge", "plantingStrip", [1.6, 1.6]),
        ("right-walk", "sidewalk", [2.5, 2.5]),
    ] {
        let width = LinearWidthProfile::try_new(start, end)?;
        let band = FacilityBandInput::try_new(key, kind, width, owner()?)?;
        all.push(Declaration::FacilityBand(band));
    }
    use RoadEditingLaneDirection::{Backward, Forward};
    lanes(&mut all, "back", ["back-outer", "back-inner"], Backward)?;
    lanes(&mut all, "ahead", ["ahead-inner", "ahead-outer"], Forward)?;
    Ok(all)
}

/// 同一方向的两条车道，和它们之间的标线。
fn lanes(
    all: &mut Vec<Declaration>,
    key: &str,
    names: [&str; 2],
    direction: RoadEditingLaneDirection,
) -> Result<(), Box<dyn Error>> {
    let members = [lane(key, names[0])?, lane(key, names[1])?];
    let sides = members.clone().map(AuthoringLane);
    // 变道规则：1 允许，2 禁止；两个方向都管。
    let rule = |name, effect, stations| {
        let payload = BoundaryPayloadInput::CrossingRule {
            directions: 3,
            effect,
        };
        border([&sides[0], &sides[1]], name, stations, payload)
    };
    let rules = vec![
        rule("may-change", 1, [None, Some(NO_CHANGE)]),
        rule("no-change", 2, [Some(NO_CHANGE), None]),
    ];
    all.push(Declaration::RoadSection(
        RoadSectionInput::try_new(key, "motorLane", members.into(), owner()?)?
            .with_boundary_extents(rules),
    ));
    for name in names {
        let edge = LaneEdgeReference::local(name)?;
        let width = LinearWidthProfile::try_new(LANE_WIDTH, LANE_WIDTH)?;
        let lane = AuthoringLaneInput::try_new(name, edge, direction, width, None, section(key)?)?;
        all.push(Declaration::AuthoringLane(
            lane.with_wheel_support(Some(true)),
        ));
        let edge = LaneEdgeInput::try_new(name, SPEED_LIMIT, vec![], None)?;
        all.push(Declaration::LaneEdge(edge));
    }
    Ok(())
}

/// 沿整条路的路缘；`sides` 是它的左右两边离边界多远，向左为正。
fn kerb(members: [&BoundaryMemberInput; 2], sides: [f64; 2]) -> BoundaryExtentInput {
    let end = CurbEndInput {
        left_offset_meters: sides[0],
        right_offset_meters: sides[1],
        bottom_height_meters: 0.0,
        top_height_meters: KERB[1],
    };
    let payload = BoundaryPayloadInput::Curb {
        low: end,
        high: end,
        parameter_error_meters: 0.0,
    };
    border(members, "curb", [None, None], payload)
}

/// 第 `index` 节护栏，立在边界右侧的绿化带里。
fn rail(members: [&BoundaryMemberInput; 2], index: u32) -> BoundaryExtentInput {
    let start = RAIL_START + RAIL * f64::from(index);
    let payload = BoundaryPayloadInput::Guardrail {
        anchor_role: 1,
        lateral_offset_meters: -0.6,
        // 外侧的弧比中线长，一节也要长一些才能首尾相接。
        horizontal_length_meters: RAIL * 1.05,
        radius_meters: 0.12,
        bottom_height_meters: 0.0,
        top_height_meters: 0.8,
        parameter_error_meters: 0.0,
    };
    let stations = [Some(start), Some(start + RAIL)];
    border(members, &format!("rail-{index}"), stations, payload)
}

/// 两个相邻成员之间的一段边界；站位为空表示到路的尽头。
fn border(
    [left, right]: [&BoundaryMemberInput; 2],
    name: &str,
    stations: [Option<f64>; 2],
    payload: BoundaryPayloadInput,
) -> BoundaryExtentInput {
    let [low, high] =
        stations.map(|at| at.map_or(BoundaryStation::CorridorEndpoint, BoundaryStation::Fixed));
    BoundaryExtentInput {
        left: left.clone(),
        right: right.clone(),
        kind: if matches!(payload, BoundaryPayloadInput::CrossingRule { .. }) {
            BoundaryExtentKind::Rule
        } else {
            BoundaryExtentKind::Obstacle
        },
        local_key: name.into(),
        low,
        high,
        payload: Some(payload),
        canvas_selection: None,
    }
}

fn owner() -> Result<RoadCorridorReference, DiagnosticBundle> {
    RoadCorridorReference::local(ROAD)
}

fn section(key: &str) -> Result<RoadSectionReference, DiagnosticBundle> {
    RoadSectionReference::owner_scoped(vec![ROAD.into()], key)
}

fn lane(section: &str, key: &str) -> Result<AuthoringLaneReference, DiagnosticBundle> {
    AuthoringLaneReference::owner_scoped(vec![ROAD.into(), section.into()], key)
}

fn band(key: &str) -> Result<FacilityBandReference, DiagnosticBundle> {
    FacilityBandReference::owner_scoped(vec![ROAD.into()], key)
}
