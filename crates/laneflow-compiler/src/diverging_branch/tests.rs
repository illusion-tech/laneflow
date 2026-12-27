//! 分流邻接关系的推导：四种让开情形、路口内的分流、搜索终止与失败诊断。

use laneflow_static_contract::{EntityKind, StableId};

use crate::{
    AuthoringLaneInput, CanonicalFrameInput, CanonicalPoint3F32Input, CompilationOutput,
    CompilationUnitBuilder, CompileLimitDimension, CompileProfile, Compiler,
    CorridorElementReference, DiagnosticBundle, DiagnosticCode, DiagnosticPayload,
    DivergingBranchFailure, IidmVehicleProfileInput, JunctionInput, JunctionReference,
    LaneEdgeGeometryInput, LaneEdgeInput, LaneEdgeReference, ManeuverPathInput, MovementInput,
    MovementReference, ParticipantClassInput, ParticipantClassReference, RigidTwoAxleGeometryInput,
    RoadCorridorInput, RoadSectionInput, RoadSectionReference, RoadVehicleGeometryInput,
    SourceModuleHeader, SourceModuleHeaderInput, SyntheticModule, SyntheticModuleBuilder,
    VehicleProfileInput, derive_canonical_stable_id_v1,
};

use super::distance::COMPARED_SEGMENTS;
use crate::test_support::CAR_GEOMETRY;

const NAMESPACE: &str = "city/diverging";
/// 本组用例的判定间距（米）。
const WIDTH: f64 = 2.0;

type Point = [f64; 3];

struct Edge {
    key: &'static str,
    points: Vec<Point>,
    successors: Vec<&'static str>,
}

/// 一个按折线搭起的路网；边长取折线长度。
pub(crate) struct Network {
    edges: Vec<Edge>,
    /// 路段：每项是一条车道依次经过的边。
    sections: Vec<Vec<Vec<&'static str>>>,
    /// 机动路径，含入口与出口。
    maneuvers: Vec<Vec<&'static str>>,
    pub(crate) geometry: bool,
    pub(crate) widths: Vec<f64>,
    default_width_mm: u32,
    roads: Vec<(&'static str, u32)>,
    profile: CompileProfile,
}

impl Network {
    pub(crate) fn new() -> Self {
        Self {
            edges: Vec::new(),
            sections: Vec::new(),
            maneuvers: Vec::new(),
            geometry: true,
            widths: vec![WIDTH],
            default_width_mm: 2000,
            roads: Vec::new(),
            profile: CompileProfile::single_network_10k_stable_entities(),
        }
    }

    /// 平面折线，坐标为 `(x, z)`。
    pub(crate) fn edge(
        mut self,
        key: &'static str,
        points: &[[f64; 2]],
        successors: &[&'static str],
    ) -> Self {
        self.edges.push(Edge {
            key,
            points: points.iter().map(|[x, z]| [*x, 0.0, *z]).collect(),
            successors: successors.to_vec(),
        });
        self
    }

    fn edge_3d(mut self, key: &'static str, points: &[Point], successors: &[&'static str]) -> Self {
        self.edges.push(Edge {
            key,
            points: points.to_vec(),
            successors: successors.to_vec(),
        });
        self
    }

    fn section(mut self, lanes: &[&[&'static str]]) -> Self {
        self.sections
            .push(lanes.iter().map(|lane| lane.to_vec()).collect());
        self
    }

    fn maneuver(mut self, edges: &[&'static str]) -> Self {
        self.maneuvers.push(edges.to_vec());
        self
    }

    fn module(&self) -> Result<SyntheticModule, DiagnosticBundle> {
        let limits = self.profile.clone();
        let header = SourceModuleHeader::new(
            SourceModuleHeaderInput {
                vehicle_design: {
                    let mut d = crate::road_editing::NetworkVehicleDesign::PASSENGER;
                    d.default_vehicle.width_mm = self.default_width_mm;
                    d
                },
                authoring_namespace_id: NAMESPACE,
                source_document_key: "diverging.document",
                generator_build_id: "git:0123456789abcdef",
                parameters_and_inputs_digest: [0x11; 32],
                frontend_options_digest: [0x22; 32],
                random_seed: None,
                provenance: "repository:laneflow",
            },
            &limits,
        )?;
        let mut module = SyntheticModuleBuilder::new(header, &limits)?;
        module.add_participant_class(ParticipantClassInput {
            participant_class_key: "road",
            extends: None,
        })?;
        for (index, width) in self.widths.iter().enumerate() {
            module.add_vehicle_profile(VehicleProfileInput {
                geometry: car_of_width(*width),
                vehicle_profile_key: &format!("car-{index}"),
                participant_class: ParticipantClassReference::local("road"),
                iidm: IidmVehicleProfileInput {
                    length_meters: 4.5,
                    desired_speed_meters_per_second: 13.75,
                    min_gap_meters: 2.0,
                    time_headway_seconds: 1.4,
                    max_acceleration_meters_per_second_squared: 1.8,
                    comfortable_deceleration_meters_per_second_squared: 2.0,
                    emergency_deceleration_meters_per_second_squared: 4.5,
                },
            })?;
        }
        for edge in &self.edges {
            let successors: Vec<_> = edge
                .successors
                .iter()
                .copied()
                .map(LaneEdgeReference::local)
                .collect();
            module.add_lane_edge_with_design(
                LaneEdgeInput {
                    lane_edge_key: edge.key,
                    length_meters: length(&edge.points),
                    speed_limit_meters_per_second: 10.0,
                    successors: &successors,
                },
                self.roads
                    .iter()
                    .find(|(k, _)| *k == edge.key)
                    .map(|&(_, width_mm)| laneflow_static_contract::DesignVehicle {
                        width_mm,
                        ..laneflow_static_contract::NetworkVehicleDesign::PASSENGER.default_vehicle
                    }),
            )?;
        }
        for (section_index, lanes) in self.sections.iter().enumerate() {
            let chains: Vec<Vec<_>> = lanes
                .iter()
                .map(|lane| lane.iter().copied().map(LaneEdgeReference::local).collect())
                .collect();
            let keys: Vec<_> = (0..lanes.len())
                .map(|lane| format!("lane-{section_index}-{lane}"))
                .collect();
            let lanes: Vec<_> = chains
                .iter()
                .zip(&keys)
                .map(|(chain, key)| AuthoringLaneInput {
                    authoring_lane_key: key,
                    edge_chain: chain,
                    lane_group: None,
                })
                .collect();
            let section = format!("section-{section_index}");
            module.add_road_section(RoadSectionInput {
                road_section_key: &section,
                kind_id: "motorLane",
                lanes: &lanes,
            })?;
            module.add_road_corridor(RoadCorridorInput {
                road_corridor_key: &format!("corridor-{section_index}"),
                reference_section: RoadSectionReference::local(&section),
                elements: &[CorridorElementReference::road_section(
                    RoadSectionReference::local(&section),
                )],
            })?;
        }
        if !self.maneuvers.is_empty() {
            module.add_junction(JunctionInput {
                junction_key: "junction",
            })?;
        }
        for (index, path) in self.maneuvers.iter().enumerate() {
            let movement = format!("movement-{index}");
            module.add_movement(MovementInput {
                movement_key: &movement,
                junction: JunctionReference::local("junction"),
                directed_entry_approach_key: "entry",
                directed_exit_approach_key: &format!("exit-{index}"),
                turn_direction: None,
            })?;
            let internal: Vec<_> = path[1..path.len() - 1]
                .iter()
                .copied()
                .map(LaneEdgeReference::local)
                .collect();
            module.add_maneuver_path(ManeuverPathInput {
                maneuver_path_key: &format!("path-{index}"),
                movement: MovementReference::local(&movement),
                entry_edge: LaneEdgeReference::local(path[0]),
                internal_edges: &internal,
                exit_edge: LaneEdgeReference::local(path[path.len() - 1]),
            })?;
        }
        if self.geometry {
            let points: Vec<Vec<_>> = self
                .edges
                .iter()
                .map(|edge| {
                    edge.points
                        .iter()
                        .map(|[x, y, z]| CanonicalPoint3F32Input {
                            x: *x as f32,
                            y: *y as f32,
                            z: *z as f32,
                        })
                        .collect()
                })
                .collect();
            let geometries: Vec<_> = self
                .edges
                .iter()
                .zip(&points)
                .map(|(edge, points)| LaneEdgeGeometryInput {
                    lane_edge: LaneEdgeReference::local(edge.key),
                    centerline_points: points,
                })
                .collect();
            module.add_canonical_frame(CanonicalFrameInput {
                canonical_frame_key: "frame",
                lane_edge_geometries: &geometries,
            })?;
        }
        module.finish()
    }

    pub(crate) fn compile(&self) -> Result<CompilationOutput, DiagnosticBundle> {
        let mut unit = CompilationUnitBuilder::new(self.profile.clone());
        unit.add_synthetic_module(self.module()?)?;
        Compiler::new().compile(unit.build()?)
    }

    fn rows(&self) -> Vec<Row> {
        self.describe(&self.compile().unwrap_or_else(|error| {
            panic!(
                "{:?}",
                error
                    .diagnostics()
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            )
        }))
    }

    /// 以边名列出各行，次序与制品相同。
    fn describe(&self, output: &CompilationOutput) -> Vec<Row> {
        let lir = output.lir().unit();
        let name = |ordinal: laneflow_static_contract::LaneEdgeOrdinal| {
            let id = lir.lane_edges[ordinal.index()].stable_id;
            self.edges
                .iter()
                .map(|edge| edge.key)
                .find(|key| {
                    let expected =
                        derive_canonical_stable_id_v1(EntityKind::LaneEdge, NAMESPACE, key)
                            .unwrap();
                    StableId::from_untyped(expected) == id
                })
                .unwrap()
        };
        lir.diverging_branches
            .iter()
            .map(|row| Row {
                shared: name(row.shared_edge),
                follower: lir.diverging_branch_edges[row.follower.as_usize_range()]
                    .iter()
                    .copied()
                    .map(name)
                    .collect(),
                leader: lir.diverging_branch_edges[row.leader.as_usize_range()]
                    .iter()
                    .copied()
                    .map(name)
                    .collect(),
                clearance_mm: row.clearance_mm,
                advance_mm: row.projection_advance_mm,
            })
            .collect()
    }

    fn failure(&self) -> (DiagnosticCode, DiagnosticPayload) {
        let error = self.compile().err().expect("应编译失败");
        assert_eq!(error.diagnostics().len(), 1);
        let diagnostic = &error.diagnostics()[0];
        assert!(diagnostic.primary_location().is_some());
        assert_eq!(diagnostic.related_locations().len(), 2);
        (diagnostic.code(), diagnostic.payload().clone())
    }
}

fn car_of_width(width_m: f64) -> RoadVehicleGeometryInput {
    let RoadVehicleGeometryInput::RigidTwoAxle(car) = CAR_GEOMETRY else {
        unreachable!("测试车型是刚性双轴车")
    };
    RoadVehicleGeometryInput::RigidTwoAxle(RigidTwoAxleGeometryInput { width_m, ..car })
}

#[derive(Clone, Debug, PartialEq)]
struct Row {
    shared: &'static str,
    follower: Vec<&'static str>,
    leader: Vec<&'static str>,
    clearance_mm: u32,
    advance_mm: u32,
}

fn length(points: &[Point]) -> f64 {
    points
        .windows(2)
        .map(|pair| {
            let delta: [f64; 3] = core::array::from_fn(|axis| pair[1][axis] - pair[0][axis]);
            delta.iter().map(|value| value * value).sum::<f64>().sqrt()
        })
        .sum()
}

#[track_caller]
fn find<'r>(rows: &'r [Row], follower: &[&str], leader: &[&str]) -> &'r Row {
    let matching: Vec<_> = rows
        .iter()
        .filter(|row| row.follower == follower && row.leader == leader)
        .collect();
    assert_eq!(
        matching.len(),
        1,
        "后车 {follower:?}、前车 {leader:?}：{rows:#?}"
    );
    matching[0]
}

/// 结果是向上取整的毫米数；坐标以 `f32` 保存，允许相差 2 mm。
#[track_caller]
fn assert_mm(actual: u32, expected_meters: f64) {
    let expected = expected_meters * 1_000.0;
    assert!(
        (f64::from(actual) - expected).abs() <= 2.0,
        "实际 {actual} mm，应为 {expected} mm"
    );
}

/// 供容量用例合并的模块：一处分流，两个方向各一行。
pub(crate) fn oblique_module() -> SyntheticModule {
    oblique().module().unwrap()
}

/// 直行，以及按 3:4:5 斜向分出的一条边。
pub(crate) fn oblique() -> Network {
    Network::new()
        .edge("entry", &[[-50.0, 0.0], [0.0, 0.0]], &["through", "turn"])
        .edge("through", &[[0.0, 0.0], [100.0, 0.0]], &[])
        .edge("turn", &[[0.0, 0.0], [80.0, 60.0]], &[])
}

#[test]
fn separated_branches_clear_where_centerlines_reach_the_widest_vehicle() {
    let rows = oblique().rows();
    assert_eq!(rows.len(), 2);
    // 转弯的前车沿自己的分支走 s，离直行中心线 0.6 s，最近点里程 0.8 s。
    let turning = find(&rows, &["through"], &["turn"]);
    assert_mm(turning.clearance_mm, WIDTH / 0.6);
    assert_mm(turning.advance_mm, WIDTH / 0.6 * 0.2);
    // 互换前后车是另一对关系；这一处两条直线对称，数值恰好相同。
    let through = find(&rows, &["turn"], &["through"]);
    assert_mm(through.clearance_mm, WIDTH / 0.6);
    assert_mm(through.advance_mm, WIDTH / 0.6 * 0.2);
}

#[test]
fn widest_profile_does_not_change_the_road_separation() {
    let mut network = oblique();
    network.widths = vec![1.8, 3.0, 2.2];
    for row in network.rows() {
        assert_mm(row.clearance_mm, WIDTH / 0.6);
    }
}

#[test]
fn directions_differ_when_one_branch_bends_later() {
    // 前车直行时，后车分支先直行 10 m 再转弯；前车转弯时，直行分支是另一对关系。
    let rows = Network::new()
        .edge("entry", &[[-50.0, 0.0], [0.0, 0.0]], &["through", "turn"])
        .edge("through", &[[0.0, 0.0], [100.0, 0.0]], &[])
        .edge("turn", &[[0.0, 0.0], [10.0, 0.0], [10.0, 40.0]], &[])
        .rows();
    let turning = find(&rows, &["through"], &["turn"]);
    assert_mm(turning.clearance_mm, 12.0);
    assert_mm(turning.advance_mm, 2.0);
    let through = find(&rows, &["turn"], &["through"]);
    assert_mm(through.clearance_mm, 12.0);
    assert_mm(through.advance_mm, 2.0);
}

#[test]
fn geometry_is_required_and_vehicle_profiles_are_optional() {
    let mut network = oblique();
    network.geometry = false;
    assert!(network.rows().is_empty());
    let mut network = oblique();
    network.widths.clear();
    assert_eq!(network.rows(), oblique().rows());
}

#[test]
fn rejoining_branches_clear_at_the_shared_edge() {
    // 两条分支始终相距不足 2 m，随后重新共边。
    let rows = Network::new()
        .edge("entry", &[[-50.0, 0.0], [0.0, 0.0]], &["left", "right"])
        .edge("left", &[[0.0, 0.0], [10.0, 0.5], [20.0, 0.0]], &["exit"])
        .edge("right", &[[0.0, 0.0], [10.0, -0.5], [20.0, 0.0]], &["exit"])
        .edge("exit", &[[20.0, 0.0], [80.0, 0.0]], &[])
        .rows();
    assert_eq!(rows.len(), 2);
    let expected = length(&[[0.0, 0.0, 0.0], [10.0, 0.0, 0.5], [20.0, 0.0, 0.0]]);
    assert_mm(find(&rows, &["left"], &["right"]).clearance_mm, expected);
    assert_mm(find(&rows, &["right"], &["left"]).clearance_mm, expected);
}

#[test]
fn parallel_lanes_clear_when_the_distance_stops_growing() {
    // 相邻车道相距 1.5 m，小于最宽车辆；展宽段走完后不再增大。
    let network = Network::new()
        .edge("entry", &[[-50.0, 0.0], [0.0, 0.0]], &["left", "right"])
        .edge("left", &[[0.0, 0.0], [100.0, 0.0]], &[])
        .edge("right", &[[0.0, 0.0], [20.0, 1.5], [100.0, 1.5]], &[])
        .section(&[&["left"], &["right"]]);
    let rows = network.rows();
    let taper = length(&[[0.0, 0.0, 0.0], [20.0, 0.0, 1.5]]);
    // 距离再增大 10 mm 就到 1.5 m 处。
    assert_mm(
        find(&rows, &["left"], &["right"]).clearance_mm,
        taper * (1.49 / 1.5),
    );
}

#[test]
fn parallel_lanes_look_ahead_along_the_whole_section() {
    // 车道由两条边相接，第二条边上才继续展宽；先不足 10 mm 的停顿不算并行。
    let rows = Network::new()
        .edge("entry", &[[-50.0, 0.0], [0.0, 0.0]], &["left-a", "right-a"])
        .edge("left-a", &[[0.0, 0.0], [40.0, 0.0]], &["left-b"])
        .edge("left-b", &[[40.0, 0.0], [120.0, 0.0]], &[])
        .edge(
            "right-a",
            &[[0.0, 0.0], [10.0, 0.5], [40.0, 0.5]],
            &["right-b"],
        )
        .edge("right-b", &[[40.0, 0.5], [50.0, 1.5], [120.0, 1.5]], &[])
        .section(&[&["left-a", "left-b"], &["right-a", "right-b"]])
        .rows();
    let row = find(&rows, &["left-a", "left-b"], &["right-a", "right-b"]);
    let before = length(&[[0.0, 0.0, 0.0], [10.0, 0.0, 0.5], [40.0, 0.0, 0.5]]);
    let widening = length(&[[40.0, 0.0, 0.5], [50.0, 0.0, 1.5]]);
    assert_mm(row.clearance_mm, before + widening * 0.99);
}

#[test]
fn branch_end_clears_when_no_successor_exists() {
    // 前车分支 5 m 后结束，两条线始终没有分开。
    let rows = Network::new()
        .edge("entry", &[[-50.0, 0.0], [0.0, 0.0]], &["long", "short"])
        .edge("long", &[[0.0, 0.0], [100.0, 0.0]], &[])
        .edge("short", &[[0.0, 0.0], [5.0, 0.5]], &[])
        .rows();
    assert_mm(
        find(&rows, &["long"], &["short"]).clearance_mm,
        length(&[[0.0, 0.0, 0.0], [5.0, 0.0, 0.5]]),
    );
}

/// 转弯分支还没让开就再次分流。
pub(crate) fn forked_turn() -> Network {
    Network::new()
        .edge("entry", &[[-50.0, 0.0], [0.0, 0.0]], &["through", "turn"])
        .edge("through", &[[0.0, 0.0], [100.0, 0.0]], &[])
        .edge("turn", &[[0.0, 0.0], [10.0, 1.0]], &["near", "far"])
        .edge("near", &[[10.0, 1.0], [30.0, 1.0], [30.0, 40.0]], &[])
        .edge("far", &[[10.0, 1.0], [40.0, 41.0]], &[])
}

#[test]
fn search_follows_every_successor_of_both_branches() {
    // 前车分支还没让开就再次分流，每条后继各得一对关系。
    let rows = forked_turn().rows();
    let stem = length(&[[0.0, 0.0, 0.0], [10.0, 0.0, 1.0]]);
    assert_mm(
        find(&rows, &["through"], &["turn", "near"]).clearance_mm,
        stem + 21.0,
    );
    assert_mm(
        find(&rows, &["through"], &["turn", "far"]).clearance_mm,
        stem + 1.0 / 0.8,
    );
    // 行序按边序号严格递增且互不相同。
    let output = forked_turn().compile().unwrap();
    let lir = output.lir().unit();
    let keys: Vec<_> = lir
        .diverging_branches
        .iter()
        .map(|row| {
            (
                row.shared_edge,
                &lir.diverging_branch_edges[row.follower.as_usize_range()],
                &lir.diverging_branch_edges[row.leader.as_usize_range()],
            )
        })
        .collect();
    assert!(keys.windows(2).all(|pair| pair[0] < pair[1]));
}

/// 路口内的一条直行与一条先离开、再靠近、最后分开的转弯。
fn junction(weave: bool) -> Network {
    let turn: &[[f64; 2]] = if weave {
        &[[0.0, 0.0], [4.0, 3.0], [8.0, 0.5], [20.0, 9.5]]
    } else {
        &[[0.0, 0.0], [20.0, 15.0]]
    };
    let end = turn[turn.len() - 1];
    Network::new()
        .edge("entry", &[[-50.0, 0.0], [0.0, 0.0]], &["straight", "turn"])
        .edge("straight", &[[0.0, 0.0], [30.0, 0.0]], &["exit-a"])
        .edge("turn", turn, &["exit-b"])
        .edge("exit-a", &[[30.0, 0.0], [100.0, 0.0]], &[])
        .edge("exit-b", &[end, [end[0], end[1] + 60.0]], &[])
        .maneuver(&["entry", "straight", "exit-a"])
        .maneuver(&["entry", "turn", "exit-b"])
}

#[test]
fn junction_divergence_uses_the_last_separation_before_the_exit() {
    let rows = junction(false).rows();
    assert_mm(
        find(&rows, &["straight"], &["turn"]).clearance_mm,
        WIDTH / 0.6,
    );
    // 中途曾达到 2 m，又靠近到 0.5 m；取最后一次分开处。
    let rows = junction(true).rows();
    let before = length(&[[0.0, 0.0, 0.0], [4.0, 0.0, 3.0], [8.0, 0.0, 0.5]]);
    assert_mm(
        find(&rows, &["straight"], &["turn"]).clearance_mm,
        before + 1.5 / 0.6,
    );
}

#[test]
fn junction_divergence_continues_on_the_exit_lane() {
    // 到出口车道起点仍未分开，沿出口车道取首次达到处。
    let rows = Network::new()
        .edge(
            "entry",
            &[[-50.0, 0.0], [0.0, 0.0]],
            &["inner-a", "inner-b"],
        )
        .edge("inner-a", &[[0.0, 0.0], [10.0, 0.0]], &["exit-a"])
        .edge("inner-b", &[[0.0, 0.0], [10.0, 0.5]], &["exit-b"])
        .edge("exit-a", &[[10.0, 0.0], [100.0, 0.0]], &[])
        .edge("exit-b", &[[10.0, 0.5], [90.0, 60.5]], &[])
        .maneuver(&["entry", "inner-a", "exit-a"])
        .maneuver(&["entry", "inner-b", "exit-b"])
        .rows();
    let inner = length(&[[0.0, 0.0, 0.0], [10.0, 0.0, 0.5]]);
    assert_mm(
        find(&rows, &["inner-a", "exit-a"], &["inner-b", "exit-b"]).clearance_mm,
        inner + 1.5 / 0.6,
    );
}

#[test]
fn maneuver_without_internal_edges_diverges_at_the_exit() {
    let rows = Network::new()
        .edge("entry", &[[-50.0, 0.0], [0.0, 0.0]], &["exit-a", "exit-b"])
        .edge("exit-a", &[[0.0, 0.0], [100.0, 0.0]], &[])
        .edge("exit-b", &[[0.0, 0.0], [80.0, 60.0]], &[])
        .maneuver(&["entry", "exit-a"])
        .maneuver(&["entry", "exit-b"])
        .rows();
    assert_mm(
        find(&rows, &["exit-a"], &["exit-b"]).clearance_mm,
        WIDTH / 0.6,
    );
}

#[test]
fn shared_internal_edge_is_a_divergence_point() {
    // 两条机动先共用一条内部边，再分开；从内部边只能沿各自的机动路径驶出。
    let rows = Network::new()
        .edge("entry", &[[-50.0, 0.0], [0.0, 0.0]], &["stem"])
        .edge("stem", &[[0.0, 0.0], [10.0, 0.0]], &["inner-a", "inner-b"])
        .edge("inner-a", &[[10.0, 0.0], [30.0, 0.0]], &["exit-a"])
        .edge("inner-b", &[[10.0, 0.0], [26.0, 12.0]], &["exit-b"])
        .edge("exit-a", &[[30.0, 0.0], [90.0, 0.0]], &[])
        .edge("exit-b", &[[26.0, 12.0], [26.0, 60.0]], &[])
        .maneuver(&["entry", "stem", "inner-a", "exit-a"])
        .maneuver(&["entry", "stem", "inner-b", "exit-b"])
        .rows();
    assert!(rows.iter().all(|row| row.shared == "stem"));
    assert_eq!(rows.len(), 2);
    assert_mm(
        find(&rows, &["inner-a"], &["inner-b"]).clearance_mm,
        WIDTH / 0.6,
    );
}

#[test]
fn stacked_levels_separate_by_height() {
    // 两条分支平面重合，一条爬升；三维距离达到判定间距后让开。
    let rows = Network::new()
        .edge("entry", &[[-50.0, 0.0], [0.0, 0.0]], &["lower", "upper"])
        .edge("lower", &[[0.0, 0.0], [200.0, 0.0]], &[])
        .edge_3d("upper", &[[0.0, 0.0, 0.0], [160.0, 12.0, 0.0]], &[])
        .rows();
    let slope = length(&[[0.0, 0.0, 0.0], [160.0, 12.0, 0.0]]);
    assert_mm(
        find(&rows, &["lower"], &["upper"]).clearance_mm,
        WIDTH * slope / 12.0,
    );
}

#[test]
fn follower_branch_stops_when_it_returns_to_a_travelled_edge() {
    // 后车分支很短，随后绕小圈回到走过的边；按已走过的几何仍能求出前车直行的让开位置。
    let rows = Network::new()
        .edge("entry", &[[-50.0, 0.0], [0.0, 0.0]], &["turn", "leave"])
        .edge("leave", &[[0.0, 0.0], [100.0, 0.0]], &[])
        .edge("turn", &[[0.0, 0.0], [0.0, -3.0]], &["ring-a"])
        .edge(
            "ring-a",
            &[[0.0, -3.0], [-0.2, -3.0], [-0.2, -2.8]],
            &["ring-b"],
        )
        .edge("ring-b", &[[-0.2, -2.8], [0.0, -3.0]], &["ring-a"])
        .rows();
    assert_eq!(rows.len(), 2);
    assert_mm(find(&rows, &["turn"], &["leave"]).clearance_mm, WIDTH);
    assert_mm(find(&rows, &["leave"], &["turn"]).clearance_mm, WIDTH);
}

#[test]
fn leader_branch_that_never_clears_is_rejected() {
    // 前车分支绕着小圈行驶，始终离后车分支不足 2 m。
    let network = Network::new()
        .edge("entry", &[[-50.0, 0.0], [0.0, 0.0]], &["ring-a", "leave"])
        .edge("leave", &[[0.0, 0.0], [100.0, 0.0]], &[])
        .edge(
            "ring-a",
            &[[0.0, 0.0], [1.0, -0.5], [1.0, -1.5]],
            &["ring-b"],
        )
        .edge(
            "ring-b",
            &[[1.0, -1.5], [0.0, -1.5], [1.0, -0.5]],
            &["ring-c"],
        )
        .edge("ring-c", &[[1.0, -0.5], [1.0, -1.5]], &["ring-b"]);
    let (code, payload) = network.failure();
    assert_eq!(code, DiagnosticCode::DivergingBranchNeverClears);
    let DiagnosticPayload::DivergingBranch {
        shared_edge_key,
        follower_branch_keys,
        leader_branch_keys,
        failure,
    } = payload
    else {
        panic!("载荷种类不符");
    };
    assert_eq!(&*shared_edge_key, "entry");
    assert_eq!(&*follower_branch_keys[0], "leave");
    assert_eq!(
        leader_branch_keys
            .iter()
            .map(|key| &**key)
            .collect::<Vec<_>>(),
        ["ring-a", "ring-b", "ring-c"]
    );
    assert_eq!(failure, DivergingBranchFailure::NeverClears);
}

#[test]
fn search_budget_is_enforced_with_its_own_diagnostic() {
    let mut network = oblique();
    // 两对分支各经过两条边。
    network.profile = network.profile.with_test_diverging_branch_search_limit(6);
    assert_eq!(network.rows().len(), 2);
    network.profile = network.profile.with_test_diverging_branch_search_limit(5);
    let (code, payload) = network.failure();
    assert_eq!(code, DiagnosticCode::DivergingBranchSearchLimit);
    let DiagnosticPayload::DivergingBranch {
        shared_edge_key,
        failure,
        ..
    } = &payload
    else {
        panic!("载荷种类不符");
    };
    assert_eq!(&**shared_edge_key, "entry");
    assert_eq!(
        *failure,
        DivergingBranchFailure::SearchLimitExceeded {
            limit: 5,
            observed: 6,
        }
    );
}

#[test]
fn row_count_is_admitted_by_the_canonical_capacity() {
    let mut network = oblique();
    let dimension = laneflow_static_contract::CanonicalNetworkDimension::DivergingBranchCount;
    network.profile = network.profile.with_test_canonical_limit(dimension, 2);
    assert_eq!(network.rows().len(), 2);
    network.profile = network.profile.with_test_canonical_limit(dimension, 1);
    let error = network.compile().err().unwrap();
    assert!(matches!(
        error.diagnostics()[0].payload(),
        DiagnosticPayload::CompileLimitExceeded {
            dimension: CompileLimitDimension::DivergingBranchCount,
            limit: 1,
            observed: 2,
        }
    ));
}

/// 逐点密集取样得到的让开位置与投影提前量，只用于核对解析结果。
///
/// 前车里程小于 `junction` 时在路口内，取最后一次分开处；此后取首次分开处。
fn sampled(
    follower: &[Point],
    leader: &[Point],
    junction: f64,
    separation: f64,
) -> Option<(f64, f64)> {
    const STEP: f64 = 0.001;
    let nearest = |point: Point| {
        let mut travelled = 0.0;
        let mut best = (f64::INFINITY, 0.0);
        for pair in follower.windows(2) {
            let direction: [f64; 3] = core::array::from_fn(|axis| pair[1][axis] - pair[0][axis]);
            let offset: [f64; 3] = core::array::from_fn(|axis| point[axis] - pair[0][axis]);
            let squared: f64 = direction.iter().map(|value| value * value).sum();
            let foot = (offset
                .iter()
                .zip(direction)
                .map(|(left, right)| left * right)
                .sum::<f64>()
                / squared)
                .clamp(0.0, 1.0);
            let distance = offset
                .iter()
                .zip(direction)
                .map(|(offset, direction)| offset - foot * direction)
                .map(|gap| gap * gap)
                .sum::<f64>()
                .sqrt();
            if distance < best.0 {
                best = (distance, travelled + foot * squared.sqrt());
            }
            travelled += squared.sqrt();
        }
        best
    };
    let mut travelled = 0.0;
    let mut advance = 0.0_f64;
    let mut separated = None;
    for pair in leader.windows(2) {
        let segment = length(pair);
        let count = (segment / STEP).ceil() as usize;
        for index in 0..=count {
            let ratio = index as f64 / count as f64;
            let point = core::array::from_fn(|axis| {
                pair[0][axis] + ratio * (pair[1][axis] - pair[0][axis])
            });
            let mileage = travelled + ratio * segment;
            let (distance, foot) = nearest(point);
            if distance < separation {
                separated = None;
            } else if separated.is_none() {
                separated = Some((mileage, advance));
            }
            if mileage >= junction && separated.is_some() {
                return separated;
            }
            advance = advance.max(mileage - foot);
        }
        travelled += segment;
    }
    None
}

fn raised(points: &[[f64; 2]]) -> Vec<Point> {
    points.iter().map(|[x, z]| [*x, 0.0, *z]).collect()
}

fn random_numbers() -> impl FnMut() -> f64 {
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) as f64 / (1_u64 << 53) as f64
    }
}

/// 从原点出发的 12 段折线；转角各不相同，含弯道内侧、折返与自身靠近的情形。
fn random_branch(random: &mut impl FnMut() -> f64, sharpness: f64) -> Vec<[f64; 2]> {
    let mut points = vec![[0.0_f32, 0.0]];
    let mut heading = [1.0, 0.0];
    for _ in 0..12 {
        let turn = (random() - 0.5) * sharpness;
        let [x, z] = heading;
        let rotated = [x - z * turn, z + x * turn];
        let norm = (rotated[0] * rotated[0] + rotated[1] * rotated[1]).sqrt();
        heading = [rotated[0] / norm, rotated[1] / norm];
        let step = 0.8 + random() * 4.0;
        let [last_x, last_z] = points[points.len() - 1];
        points.push([
            last_x + (heading[0] * step) as f32,
            last_z + (heading[1] * step) as f32,
        ]);
    }
    points
        .into_iter()
        .map(|[x, z]| [f64::from(x), f64::from(z)])
        .collect()
}

#[test]
fn analytic_result_matches_dense_sampling() {
    let mut compared = 0;
    let mut random = random_numbers();
    for _ in 0..200 {
        let (left, right) = (
            random_branch(&mut random, 1.2),
            random_branch(&mut random, 1.2),
        );
        let rows = Network::new()
            .edge("entry", &[[-50.0, 0.0], [0.0, 0.0]], &["left", "right"])
            .edge("left", &left, &[])
            .edge("right", &right, &[])
            .rows();
        let (left, right) = (raised(&left), raised(&right));
        for (follower, leader, names) in [
            (&left, &right, ["left", "right"]),
            (&right, &left, ["right", "left"]),
        ] {
            let row = find(&rows, &names[..1], &names[1..]);
            let Some((clearance, advance)) = sampled(follower, leader, 0.0, WIDTH) else {
                assert_mm(row.clearance_mm, length(leader));
                continue;
            };
            let actual = f64::from(row.clearance_mm) / 1_000.0;
            assert!(
                (actual - clearance).abs() <= 0.005,
                "{names:?}：{actual}，取样为 {clearance}"
            );
            let actual = f64::from(row.advance_mm) / 1_000.0;
            assert!(
                (actual - advance).abs() <= 0.02,
                "{names:?}：提前量 {actual}，取样为 {advance}"
            );
            compared += 1;
        }
    }
    assert!(compared > 300, "只比较了 {compared} 对");
}

#[test]
fn follower_branch_covers_its_whole_maneuver() {
    // 后车先斜向离开，再在下一条内部边上折回到直行线旁 0.5 m 处。折返之前走过的里程已经超过
    // 前车整条内部边，最近点也不在第一条内部边的末端。
    let away = [[0.0, 0.0], [20.0, 30.0]];
    let back = [[20.0, 30.0], [26.0, 0.5], [40.0, 12.0]];
    let exit = [[40.0, 12.0], [80.0, 12.0]];
    let network = Network::new()
        .edge(
            "entry",
            &[[-50.0, 0.0], [0.0, 0.0]],
            &["straight", "turn-a"],
        )
        .edge("straight", &[[0.0, 0.0], [30.0, 0.0]], &["exit-a"])
        .edge("exit-a", &[[30.0, 0.0], [100.0, 0.0]], &[])
        .edge("turn-a", &away, &["turn-b"])
        .edge("turn-b", &back, &["exit-b"])
        .edge("exit-b", &exit, &[])
        .maneuver(&["entry", "straight", "exit-a"])
        .maneuver(&["entry", "turn-a", "turn-b", "exit-b"]);
    let rows = network.rows();
    let follower = [&away[..], &back[1..], &exit[1..]].concat();
    let leader = [[0.0, 0.0], [30.0, 0.0], [100.0, 0.0]];
    let (clearance, advance) = sampled(&raised(&follower), &raised(&leader), 30.0, WIDTH).unwrap();
    let row = find(&rows, &["turn-a", "turn-b"], &["straight"]);
    assert_mm(row.clearance_mm, clearance);
    assert_mm(row.advance_mm, advance);
    assert!(row.clearance_mm > 28_000);
}

#[test]
fn follower_branch_covers_edges_up_to_the_next_choice() {
    // 后车分支不属于任何车道，在前车旁折返；整条一条边与在折返处切开，结果相同。
    let leader = [[0.0, 0.0], [0.0, 100.0]];
    let follower = [[0.0, 0.0], [10.0, 0.5], [0.0, 3.0]];
    let (clearance, advance) = sampled(&raised(&follower), &raised(&leader), 0.0, WIDTH).unwrap();
    let base = |edge: &'static str| {
        Network::new()
            .edge("entry", &[[-50.0, 0.0], [0.0, 0.0]], &["ahead", edge])
            .edge("ahead", &leader, &[])
    };
    let whole = base("bend").edge("bend", &follower, &[]);
    let cut = base("bend-a")
        .edge("bend-a", &follower[..2], &["bend-b"])
        .edge("bend-b", &follower[1..], &[]);
    for network in [whole, cut] {
        let rows = network.rows();
        let row = rows.iter().find(|row| row.leader == ["ahead"]).unwrap();
        assert_mm(row.clearance_mm, clearance);
        assert_mm(row.advance_mm, advance);
        assert!(row.clearance_mm > 4_900);
    }
}

/// 半径为 `radius` 米的圆环，以 64 条弦采样，末点回到原点。
fn ring(radius: f64) -> Vec<[f64; 2]> {
    let mut points: Vec<_> = (0..64)
        .map(|index| {
            let angle = core::f64::consts::TAU * f64::from(index) / 64.0;
            [radius * libm::sin(angle), radius * (1.0 - libm::cos(angle))]
        })
        .collect();
    points.push([0.0, 0.0]);
    points
}

/// 单边环路，另有一条出口；环路边的后继包括它自己。
pub(crate) fn self_loop_with_exit(radius: f64) -> Network {
    Network::new()
        .edge("round", &ring(radius), &["round", "leave"])
        .edge("leave", &[[0.0, 0.0], [80.0, 0.0]], &[])
}

/// 同一条环路，在第 `cut` 条弦的末端切成两条边。
pub(crate) fn cut_loop_with_exit(radius: f64, cut: usize) -> Network {
    let round = ring(radius);
    Network::new()
        .edge("first", &round[..=cut], &["rest"])
        .edge("rest", &round[cut..], &["first", "leave"])
        .edge("leave", &[[0.0, 0.0], [80.0, 0.0]], &[])
}

#[test]
fn self_loop_diverges_from_its_exit() {
    let rows = self_loop_with_exit(12.0).rows();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row.shared == "round"));
    // 半径 12 m 的圆离开切线 2 m 处的弧长约 7.03 m。
    let around = find(&rows, &["leave"], &["round"]);
    assert!((7_000..7_200).contains(&around.clearance_mm));
    let leaving = find(&rows, &["round"], &["leave"]);
    assert!((7_000..7_200).contains(&leaving.clearance_mm));
}

#[test]
fn cutting_a_loop_keeps_the_result() {
    // 切点在让开位置之前或之后，前车再次驶入共用边时都还没有比较过它的几何。
    for (radius, cuts) in [(12.0, [1, 5, 6, 63]), (30.0, [1, 3, 4, 63])] {
        let whole = self_loop_with_exit(radius).rows();
        for cut in cuts {
            let rows = cut_loop_with_exit(radius, cut).rows();
            assert_eq!(rows.len(), 2);
            assert!(rows.iter().all(|row| row.shared == "rest"));
            for leaves in [false, true] {
                let of = |rows: &[Row]| {
                    let row = rows.iter().find(|row| (row.leader[0] == "leave") == leaves);
                    row.cloned().unwrap()
                };
                let (whole, row) = (of(&whole), of(&rows));
                assert!(
                    whole.clearance_mm.abs_diff(row.clearance_mm) <= 2
                        && whole.advance_mm.abs_diff(row.advance_mm) <= 2,
                    "半径 {radius}，第 {cut} 条弦：{row:?}，单边时 {whole:?}"
                );
            }
        }
    }
}

#[test]
fn loop_that_never_leaves_the_exit_is_rejected_however_it_is_cut() {
    // 边长约 1 m 的小环始终离出口不足 2 m。
    let round = [[0.0, 0.0], [1.0, 0.2], [1.0, 1.2], [0.0, 1.0], [0.0, 0.0]];
    let leave = [[0.0, 0.0], [80.0, 0.0]];
    let whole = Network::new().edge("round", &round, &["round", "leave"]);
    let cut = Network::new().edge("first", &round[..3], &["rest"]).edge(
        "rest",
        &round[2..],
        &["first", "leave"],
    );
    for network in [whole, cut] {
        let (code, _) = network.edge("leave", &leave, &[]).failure();
        assert_eq!(code, DiagnosticCode::DivergingBranchNeverClears);
    }
}

/// 前车沿内侧半圆驶入直线；后车沿外侧弯道驶到分叉点，其中一条分支与前车的直线平行，相距 2 m。
///
/// 后车的里程比前车多出约 6 m。`joint` 给出时，在前车直线上的这个横坐标处插入一个共线点。
pub(crate) fn outer_curve_with_fork(width: f64, joint: Option<f64>) -> Network {
    let (mut inner, mut outer) = (Vec::new(), Vec::new());
    for index in 0..=64 {
        let ratio = f64::from(index) / 64.0;
        let angle = core::f64::consts::PI * (1.0 - ratio);
        let point = |radius: f64| [-radius * libm::sin(angle), radius * libm::cos(angle) - 24.0];
        inner.push(point(24.0));
        outer.push(point(24.0 + 2.0 * (4.0 * ratio).min(1.0)));
    }
    inner.extend(joint.map(|joint| [joint, 0.0]));
    inner.push([64.0, 0.0]);
    outer.extend([[10.0, 0.5], [12.0, 2.0]]);
    let mut network = Network::new()
        .edge("entry", &[[50.0, -48.0], inner[0]], &["inner", "outer"])
        .edge("inner", &inner, &[])
        .edge("outer", &outer, &["beside", "away"])
        .edge("beside", &[[12.0, 2.0], [30.0, 2.0], [52.0, 17.0]], &[])
        .edge("away", &[[12.0, 2.0], [52.0, 32.0]], &[]);
    network.default_width_mm = (width * 1000.0).round() as u32;
    network.widths = vec![width];
    network
}

#[test]
fn comparison_range_covers_the_road_just_past_the_nearest_point() {
    // 前车在 (13.5, 0) 的最近点恰为分叉点，相距 2.5 m；判定间距小一些时，已分开处的最近点略早于
    // 分叉点。两种情形都须计入分叉点之后平行的一段。
    for width in [2.1, 2.3, 2.49, 2.5, 2.51] {
        let network = outer_curve_with_fork(width, None);
        let [outer, beside, inner] = ["outer", "beside", "inner"].map(|key| {
            let edge = network.edges.iter().find(|edge| edge.key == key).unwrap();
            edge.points.as_slice()
        });
        let follower = [outer, &beside[1..]].concat();
        let (clearance, advance) = sampled(&follower, inner, 0.0, width).unwrap();
        for joint in [None, Some(13.4), Some(13.5), Some(13.6)] {
            let rows = outer_curve_with_fork(width, joint).rows();
            let row = find(&rows, &["outer", "beside"], &["inner"]);
            assert!((f64::from(row.clearance_mm) / 1_000.0 - clearance).abs() <= 0.02);
            assert!((f64::from(row.advance_mm) / 1_000.0 - advance).abs() <= 0.02);
        }
    }
}

#[test]
fn comparison_stops_at_the_entry_of_a_maneuver_without_internal_edges() {
    // 后车分支在 `a` 末端进入路口；出口之后折返的路段不在比较范围内。机动有没有内部边，结果相同。
    let exit = [
        [10.0, 0.5],
        [30.0, 1.5],
        [45.0, 16.0],
        [30.0, 31.0],
        [0.0, 3.0],
    ];
    let base = || {
        Network::new()
            .edge("entry", &[[-50.0, 0.0], [0.0, 0.0]], &["ahead", "a"])
            .edge("ahead", &[[0.0, 0.0], [0.0, 100.0]], &[])
    };
    let direct = base()
        .edge("a", &[[0.0, 0.0], [10.0, 0.5]], &["b"])
        .edge("b", &exit, &[])
        .maneuver(&["a", "b"]);
    let internal = base()
        .edge("a", &[[0.0, 0.0], [10.0, 0.5]], &["inner"])
        .edge("inner", &exit[..2], &["b"])
        .edge("b", &exit[1..], &[])
        .maneuver(&["a", "inner", "b"]);
    let [direct, internal] = [direct, internal].map(|network| {
        let rows = network.rows();
        find(&rows, &["a"], &["ahead"]).clone()
    });
    assert_eq!(direct, internal);
    assert_mm(direct.clearance_mm, 2.003);
}

#[test]
fn comparison_work_follows_the_number_of_segments() {
    // 几何不变，两条分支各等分成更多的边。延伸前车分支时不重新比较已经过的部分，因此比较次数
    // 与两条分支线段数的乘积成正比；两个方向各比较一遍，暂存扩容后从头搜索，另留四倍。
    let work = |count: usize| {
        let point = |side: f64, index: usize| {
            let ratio = index as f64 / count as f64;
            [32.0 * ratio, side * 1.2 * ratio]
        };
        let names: Vec<[&'static str; 2]> = (0..count)
            .map(|index| ["left", "right"].map(|side| &*format!("{side}-{index}").leak()))
            .collect();
        let mut network = Network::new().edge(
            "entry",
            &[[-50.0, 0.0], [0.0, 0.0]],
            &[names[0][0], names[0][1]],
        );
        for (lane, side) in [1.0, -1.0].into_iter().enumerate() {
            for index in 0..count {
                let next: Vec<_> = names
                    .get(index + 1)
                    .map(|name| name[lane])
                    .into_iter()
                    .collect();
                network = network.edge(
                    names[index][lane],
                    &[point(side, index), point(side, index + 1)],
                    &next,
                );
            }
        }
        network.default_width_mm = 2550;
        network.widths = vec![2.55];
        COMPARED_SEGMENTS.set(0);
        let rows = network.rows();
        assert_eq!(rows.len(), 2);
        for row in rows {
            // 每条边的长度各取整到毫米。
            assert!(row.clearance_mm.abs_diff(32_022) <= 64);
        }
        COMPARED_SEGMENTS.get()
    };
    for count in [16, 32, 64, 128] {
        let work = work(count);
        let pairs = (count * count) as u64;
        assert!(work <= pairs * 2 * 4, "每支 {count} 条边，比较 {work} 次");
    }
}

/// 两条机动在路口内展宽，驶入同一路段的相邻车道后即成为并行车道；让开位置恰在两条边的交界处。
pub(crate) fn parallel_from_the_exit() -> Network {
    Network::new()
        .edge(
            "entry",
            &[[-50.0, 0.0], [0.0, 0.0]],
            &["inner-a", "inner-b"],
        )
        .edge("inner-a", &[[0.0, 0.0], [10.0, 0.0]], &["exit-a"])
        .edge("inner-b", &[[0.0, 0.0], [10.0, 1.5]], &["exit-b"])
        .edge("exit-a", &[[10.0, 0.0], [90.0, 0.0]], &[])
        .edge("exit-b", &[[10.0, 1.5], [90.0, 1.5]], &[])
        .section(&[&["exit-a"], &["exit-b"]])
        .maneuver(&["entry", "inner-a", "exit-a"])
        .maneuver(&["entry", "inner-b", "exit-b"])
}

#[test]
fn clearance_on_an_edge_boundary_belongs_to_the_preceding_edge() {
    let rows = parallel_from_the_exit().rows();
    assert_eq!(rows.len(), 2);
    let row = find(&rows, &["inner-a"], &["inner-b"]);
    assert_mm(
        row.clearance_mm,
        length(&[[0.0, 0.0, 0.0], [10.0, 0.0, 1.5]]),
    );
    // 另一方向上，前车驶过交界后，到斜线的距离增大到 1.5 m 时，最近点才换到相邻车道。
    let row = find(&rows, &["inner-b"], &["inner-a", "exit-a"]);
    assert_mm(
        row.clearance_mm,
        length(&[[0.0, 0.0, 0.0], [10.0, 0.0, 1.5]]),
    );
}

const FOLLOWER_EDGES: [&str; 12] = [
    "f-0", "f-1", "f-2", "f-3", "f-4", "f-5", "f-6", "f-7", "f-8", "f-9", "f-10", "f-11",
];
const LEADER_EDGES: [&str; 12] = [
    "l-0", "l-1", "l-2", "l-3", "l-4", "l-5", "l-6", "l-7", "l-8", "l-9", "l-10", "l-11",
];

/// 两条折线分支，每 `stride` 段切成一条边；在路口内时各是一条机动，否则不属于任何车道。
fn cut_branches(
    follower: &[[f64; 2]],
    leader: &[[f64; 2]],
    exits: [&[[f64; 2]]; 2],
    in_junction: bool,
    stride: usize,
) -> Network {
    let count = (follower.len() - 1).div_ceil(stride);
    let mut network = Network::new().edge("entry", &[[-50.0, 0.0], [0.0, 0.0]], &["f-0", "l-0"]);
    for (points, names, exit_name, exit) in [
        (follower, &FOLLOWER_EDGES, "f-exit", exits[0]),
        (leader, &LEADER_EDGES, "l-exit", exits[1]),
    ] {
        for index in 0..count {
            let end = ((index + 1) * stride).min(points.len() - 1);
            let next = if index + 1 < count {
                names[index + 1]
            } else {
                exit_name
            };
            network = network.edge(names[index], &points[index * stride..=end], &[next]);
        }
        network = network.edge(exit_name, exit, &[]);
        if in_junction {
            let path = [&["entry"], &names[..count], &[exit_name]].concat();
            network = network.maneuver(&path);
        }
    }
    network
}

/// 随机折线搭起的路网，切边密度、路口内外各不相同。
pub(crate) fn random_networks() -> Vec<Network> {
    let mut random = random_numbers();
    (0..48)
        .map(|round| {
            let follower = random_branch(&mut random, 3.0);
            let leader = random_branch(&mut random, 1.2);
            let exit = |points: &[[f64; 2]], x: f64| {
                let end = points[points.len() - 1];
                [end, [end[0] + x, end[1]]]
            };
            let exits = [exit(&follower, 40.0), exit(&leader, 80.0)];
            cut_branches(
                &follower,
                &leader,
                [&exits[0], &exits[1]],
                round % 2 == 0,
                [12, 5, 2, 1][round / 2 % 4],
            )
        })
        .collect()
}

#[test]
fn cutting_a_branch_into_edges_keeps_the_result() {
    let mut compared = 0;
    let mut random = random_numbers();
    for round in 0..120 {
        let in_junction = round % 2 == 0;
        // 转角较大，折返后再次靠近的情形较多。
        let follower = random_branch(&mut random, 3.0);
        let leader = random_branch(&mut random, 1.2);
        let exit = |points: &[[f64; 2]], z: f64| {
            let end = points[points.len() - 1];
            [end, [end[0], end[1] + z]]
        };
        let exits = [exit(&follower, 60.0), exit(&leader, -60.0)];
        let whole = [
            [&follower[..], &exits[0][1..]].concat(),
            [&leader[..], &exits[1][1..]].concat(),
        ];
        let junction = if in_junction {
            length(&raised(&leader))
        } else {
            0.0
        };
        let Some((clearance, advance)) =
            sampled(&raised(&whole[0]), &raised(&whole[1]), junction, WIDTH)
        else {
            continue;
        };
        for stride in [12, 5, 1] {
            let rows = cut_branches(
                &follower,
                &leader,
                [&exits[0], &exits[1]],
                in_junction,
                stride,
            )
            .rows();
            let row = rows.iter().find(|row| row.leader[0] == "l-0").unwrap();
            // 每条边的长度各取整到毫米。
            let actual = f64::from(row.clearance_mm) / 1_000.0;
            assert!(
                (actual - clearance).abs() <= 0.012,
                "第 {round} 组，每 {stride} 段一条边：{actual}，取样为 {clearance}"
            );
            let actual = f64::from(row.advance_mm) / 1_000.0;
            assert!(
                (actual - advance).abs() <= 0.03,
                "第 {round} 组，每 {stride} 段一条边：提前量 {actual}，取样为 {advance}"
            );
        }
        compared += 1;
    }
    assert!(compared > 100, "只比较了 {compared} 组");
}

#[test]
fn relation_records_count_towards_the_lir_budget() {
    let mut network = oblique();
    let records = network.compile().ok().unwrap().metrics().lir_record_count();
    let limit = |records: u64| {
        CompileProfile::single_network_10k_stable_entities()
            .with_test_lir_limits(u32::try_from(records).unwrap(), 256 * 1024 * 1024)
    };
    network.profile = limit(records);
    assert_eq!(network.rows().len(), 2);
    // 两行关系与四条分支边在其余各表之后计入。
    for (limited, expected) in [(records - 1, records), (records - 7, records - 6)] {
        network.profile = limit(limited);
        let error = network.compile().err().unwrap();
        assert!(matches!(
            error.diagnostics()[0].payload(),
            DiagnosticPayload::CompileLimitExceeded {
                dimension: CompileLimitDimension::LirRecordCount,
                limit,
                observed,
            } if *limit == limited && *observed == expected
        ));
    }
}

#[test]
fn reachable_wide_road_beyond_a_fork_affects_both_directions_only() {
    let mut network = forked_turn().edge("isolated", &[[40., 60.], [120., 60.]], &[]);
    let baseline = network.rows();
    network.roads = vec![("isolated", 4600), ("turn", 1500)];
    assert_eq!(network.rows(), baseline);
    network.roads.push(("far", 3200));
    let changed = network.rows();
    let stem = length(&[[0.0, 0.0, 0.0], [10.0, 0.0, 1.0]]);
    assert_mm(
        find(&changed, &["through"], &["turn", "near"]).clearance_mm,
        stem + 22.2,
    );
    let by_design = |road: u32| {
        let mut n = forked_turn();
        n.default_width_mm = road;
        n.rows()
    };
    assert_eq!(changed, by_design(3200));
}

#[test]
fn width_reachability_includes_cycles_and_ignores_unconnected_roads() {
    let mut network = oblique().edge(
        "back",
        &[[100., 0.], [120., 0.], [120., -20.], [0., -20.], [0., 0.]],
        &["through"],
    );
    network
        .edges
        .iter_mut()
        .find(|edge| edge.key == "through")
        .unwrap()
        .successors
        .push("back");
    network.roads.push(("back", 2700));
    let rows = network.rows();
    for row in rows {
        assert_mm(row.clearance_mm, 2.7 / 0.6);
    }
}

fn width_cases() -> [(&'static str, Network); 3] {
    [
        ("base", 2000, 2000),
        ("reachable", 3200, 2000),
        ("isolated", 2000, 3200),
    ]
    .map(|(name, far, isolated)| {
        let mut network = forked_turn().edge("isolated", &[[40., 60.], [120., 60.]], &[]);
        network.roads = vec![("turn", 1500), ("far", far), ("isolated", isolated)];
        (name, network)
    })
}

#[test]
fn width_change_preserves_the_full_relation_table_at_the_exact_search_budget() {
    // 四条连接的反向传播和两处有向分流搜索合计 16 次。
    const BUDGET: u32 = 16;
    for ((name, mut network), (separation, clearance)) in
        width_cases()
            .into_iter()
            .zip([(2000, 31_050), (3200, 32_250), (2000, 31_050)])
    {
        let rows = network.rows();
        assert_eq!(rows.len(), 6);
        assert_eq!(
            find(&rows, &["through"], &["turn", "near"]).clearance_mm,
            clearance
        );
        network.profile = network
            .profile
            .with_test_diverging_branch_search_limit(BUDGET);
        assert_eq!(network.rows(), rows);
        network.profile = network
            .profile
            .with_test_diverging_branch_search_limit(BUDGET - 1);
        assert_eq!(
            network.failure().0,
            DiagnosticCode::DivergingBranchSearchLimit
        );
        println!(
            "{name} separation_mm={separation} rows={} clearance_mm={clearance} budget={BUDGET}",
            rows.len()
        );
    }
}

/// 只计分流表构建。每组使用冻结后的同一份输入，包含可达宽度索引和最终行冻结。
#[test]
#[ignore = "正式耗时须在维护者批准的安静测量窗口内采集"]
fn measure_diverging_table_width_changes() {
    const BATCH: usize = 2048;
    for (name, network) in width_cases() {
        let mut builder = CompilationUnitBuilder::new(network.profile.clone());
        builder
            .add_synthetic_module(network.module().unwrap())
            .unwrap();
        let unit = builder.build().unwrap();
        let ledger = crate::ledger::Ledger::new(unit.limits.operation_budget());
        let inputs = ledger.adopt(unit.controlled_live_bytes);
        let (mir, _) = crate::compiler::lower_validated(&unit, &ledger).unwrap();
        let frozen = crate::lir::freeze_lir_in(&unit, &mir, &ledger).unwrap();
        let build =
            || std::hint::black_box(super::derive_in(&unit, &mir, &frozen, &ledger).unwrap());
        let expected = network.rows().len();
        for _ in 0..32 {
            assert_eq!(build().rows.len(), expected);
        }
        for sample in 0..9 {
            let start = std::time::Instant::now();
            for _ in 0..BATCH {
                drop(build());
            }
            let ns = start.elapsed().as_nanos();
            println!("{name} sample={sample} builds={BATCH} total_ns={ns}");
        }
        drop(frozen);
        drop(mir);
        drop(unit);
        drop(inputs);
        ledger.close().unwrap();
    }
}
