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
            module.add_lane_edge(LaneEdgeInput {
                lane_edge_key: edge.key,
                length_meters: length(&edge.points),
                speed_limit_meters_per_second: 10.0,
                successors: &successors,
            })?;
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

/// 直行，以及按 3:4:5 斜向分出的一条边。
/// 供容量用例合并的模块：一处分流，两个方向各一行。
pub(crate) fn oblique_module() -> SyntheticModule {
    oblique().module().unwrap()
}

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
fn widest_profile_decides_the_separation() {
    let mut network = oblique();
    network.widths = vec![1.8, 3.0, 2.2];
    for row in network.rows() {
        assert_mm(row.clearance_mm, 3.0 / 0.6);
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
fn branches_without_geometry_or_vehicles_have_no_relation() {
    let mut network = oblique();
    network.geometry = false;
    assert!(network.rows().is_empty());
    let mut network = oblique();
    network.widths.clear();
    assert!(network.rows().is_empty());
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
    network.profile = network.profile.with_test_diverging_branch_search_limit(4);
    assert_eq!(network.rows().len(), 2);
    network.profile = network.profile.with_test_diverging_branch_search_limit(3);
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
            limit: 3,
            observed: 4,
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
fn sampled(follower: &[Point], leader: &[Point], separation: f64) -> Option<(f64, f64)> {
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
            if distance >= separation {
                return Some((mileage, advance));
            }
            advance = advance.max(mileage - foot);
        }
        travelled += segment;
    }
    None
}

#[test]
fn analytic_result_matches_dense_sampling() {
    // 折线转角各不相同，含弯道内侧、折返与自身靠近的情形。
    let mut state = 0x2545_f491_4f6c_dd1d_u64;
    let mut random = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) as f64 / (1_u64 << 53) as f64
    };
    let mut compared = 0;
    for _ in 0..200 {
        let mut branch = || {
            let mut points = vec![[0.0_f32, 0.0]];
            let mut heading = [1.0, 0.0];
            for _ in 0..12 {
                let turn = (random() - 0.5) * 1.2;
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
                .collect::<Vec<_>>()
        };
        let (left, right) = (branch(), branch());
        let rows = Network::new()
            .edge("entry", &[[-50.0, 0.0], [0.0, 0.0]], &["left", "right"])
            .edge("left", &left, &[])
            .edge("right", &right, &[])
            .rows();
        let raised = |points: &[[f64; 2]]| -> Vec<Point> {
            points.iter().map(|[x, z]| [*x, 0.0, *z]).collect()
        };
        let (left, right) = (raised(&left), raised(&right));
        for (follower, leader, names) in [
            (&left, &right, ["left", "right"]),
            (&right, &left, ["right", "left"]),
        ] {
            let row = find(&rows, &names[..1], &names[1..]);
            let Some((clearance, advance)) = sampled(follower, leader, WIDTH) else {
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
