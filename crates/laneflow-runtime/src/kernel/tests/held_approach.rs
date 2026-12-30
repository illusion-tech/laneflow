//! 被等候车辆挡住的来车：判断本身，以及固定步进与新车准入得到的结论。

use std::sync::{Arc, LazyLock, Mutex};

use laneflow_compiler::road_editing as lfre;
use laneflow_compiler::{
    CompilationUnitBuilder, CompileProfile, Compiler, GeometryAccuracyProfile,
    GeometryDirectionProfile, PortableDiffBase, PortableEmissionProvenance,
    derive_canonical_stable_id_v1, emit_portable_candidate,
};
use laneflow_format::{FormatLimits, check_post_emission_bundle};
use laneflow_static_contract::{
    EntityKind, LaneEdgeId, RightOfWayPolicySetId, SignalAspect, VehicleProfileOrdinal,
};
use laneflow_static_network::{
    SharedNetworkBuildLimits, SharedNetworkBuildOptions, SharedNetworkRevision, SpatialBuildOption,
    build_shared_network_revision,
};

use super::super::tick::rests_behind_leader;
use super::{farthest, held_entry_mm};
use crate::{
    CommittedNetworkSource, ExecutionConfig, PolicyPin, PublishedLfcaReference, RouteHandle,
    RouteRegisterInput, TickInput, TrafficWorld, VehicleHandle, VehicleSpawnInput, VehicleState,
    VehicleStatus, WorldConfig, WorldConfigInput, WorldId, WorldInstallInput, WorldPolicySelection,
};

const NAMESPACE: &str = "city/held-approach";
const JUNCTION: &str = "crossing";
/// 入口车道长度；停止线在末端。
const STOP_MM: u32 = 60_000;
const CAR_MM: u32 = 4_500;
const MIN_GAP_MM: u32 = 2_000;
const EMERGENCY_MM_S2: u32 = 4_000;

/// 一条机动：依次经过的路段；`gates` 是设有 Gate 的转换下标。
struct Path {
    width_mm: Option<u32>,
    length_mm: Option<u32>,
    key: &'static str,
    edges: &'static [&'static str],
    gates: &'static [u32],
    red: bool,
    prohibition: laneflow_compiler::GateProhibition,
}

const fn path(key: &'static str, edges: &'static [&'static str], gates: &'static [u32]) -> Path {
    Path {
        width_mm: None,
        length_mm: None,
        key,
        edges,
        gates,
        red: false,
        prohibition: laneflow_compiler::GateProhibition::None,
    }
}

/// 一条 stream：机动、冲突区、入口与出口（机动里的边下标和边上里程），以及让行的 stream。
struct Stream {
    key: &'static str,
    path: &'static str,
    zone: &'static str,
    entry: (u32, f64),
    exit: (u32, f64),
    yields: &'static [&'static str],
    gap_profile: &'static str,
    borrowed: bool,
    priority: Option<i32>,
    idle_priority: Option<i32>,
}

const fn stream(
    key: &'static str,
    path: &'static str,
    zone: &'static str,
    (entry, exit): ((u32, f64), (u32, f64)),
    yields: &'static [&'static str],
) -> Stream {
    Stream {
        key,
        path,
        zone,
        entry,
        exit,
        yields,
        gap_profile: "gap",
        borrowed: false,
        priority: None,
        idle_priority: None,
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Layout {
    /// 左转在停止线等候。
    AtStop,
    /// 左转在路口内等候，等候处只容得下第一辆，第二辆的车尾仍在入口车道上。
    Inside,
    /// 左转在路口内等候。等候处的第一辆已对直行让开，第二辆还没有。
    #[cfg(feature = "placement-fixtures")]
    Cleared,
    /// 路口内的等候处容得下三辆；南侧左转驶入等候处之前另有一处冲突区。
    Deep,
    /// 在停止线等候；南侧直行和北侧左转另有一处冲突，由直行让左转。
    MutualHeads,
    /// 在停止线等候；东侧直行与北侧左转共用的出口通向下一道 Gate，在那里让北侧直行。
    ExitQueue,
    /// 提前间隙只有 1 s，冲突区都紧接在 Gate 之后。路口内的等候处容得下长队，出口也通向
    /// 下一道 Gate。北侧直行在停止线让南侧左转，南侧左转在等候处让北侧直行。
    ShortGap,
}

impl Layout {
    /// 等候处离停止线的距离。
    const fn pocket_mm(self) -> u32 {
        match self {
            Self::AtStop | Self::MutualHeads | Self::ExitQueue => 0,
            Self::Inside => 6_000,
            #[cfg(feature = "placement-fixtures")]
            Self::Cleared => 12_000,
            Self::Deep => 17_500,
            Self::ShortGap => 100_000,
        }
    }

    /// 左转等候处的里程。
    const fn wait_mm(self) -> u32 {
        STOP_MM + self.pocket_mm()
    }
}

/// 南北两侧各有一条左转和一条直行共用入口车道，左转让对向直行。北侧另有一条被红灯
/// 拦住的右转。东侧直行汇入北侧左转的出口。
fn network(layout: Layout) -> Arc<SharedNetworkRevision> {
    static CACHE: LazyLock<Mutex<std::collections::BTreeMap<Layout, Arc<SharedNetworkRevision>>>> =
        LazyLock::new(Mutex::default);
    Arc::clone(
        CACHE
            .lock()
            .unwrap()
            .entry(layout)
            .or_insert_with(|| compile(layout)),
    )
}

/// 场景用路网。路段默认画在同一条直线上：冲突只由声明决定，几何只需首尾相接。从同一条车道分出的两条
/// 分支须用 `curves` 画开，否则始终不分开，后车会一直跟着旁支前车。
struct Network {
    /// 路口外的道路及其起止位置（米）。
    roads: Vec<(&'static str, f64, f64)>,
    /// 不经过路口、首尾直接相连的道路。
    links: Vec<(&'static str, &'static str)>,
    /// 路口内的路段及其起止位置（米）。
    turns: Vec<(&'static str, f64, f64)>,
    paths: Vec<Path>,
    streams: Vec<Stream>,
    /// 提前间隙与滞后间隙（毫秒）。
    gap_ms: (u64, u64),
    /// 各车型；其余参数相同。
    profiles: Vec<Profile>,
    /// 停车设施各入口所在的道路及里程（米）。
    parking: Vec<(&'static str, f64)>,
    /// 不在默认直线上的路段。
    curves: Vec<(&'static str, Curve)>,
}

/// 车长、车宽和最小间距（米），以及最大加速度（m/s²）。
#[derive(Clone, Copy)]
struct Profile {
    length_m: f64,
    width_m: f64,
    min_gap_m: f64,
    max_accel: f64,
}

const CAR: Profile = Profile {
    length_m: 4.5,
    width_m: 1.9,
    min_gap_m: 2.0,
    max_accel: 1.5,
};

fn with_gaps(min_gaps_m: &[f64]) -> Vec<Profile> {
    let profile = |&min_gap_m| Profile { min_gap_m, ..CAR };
    min_gaps_m.iter().map(profile).collect()
}

/// 一条曲线。里程 `pivot` 处位于 `origin`，朝向与 x 轴成 `heading` 弧度；此前是直线，此后依次是各段
/// 圆弧（长度和半径，正负表示两个方向），再是直线。
#[derive(Clone)]
struct Curve {
    pivot: f64,
    origin: [f64; 2],
    heading: f64,
    arcs: Vec<(f64, f64)>,
}

/// 左右分支的转弯半径（米）。
const TURN_M: f64 = 10.0;

impl Curve {
    /// 默认直线上从 `pivot` 起转过四分之一圆。
    fn turn(pivot: f64, radius: f64) -> Self {
        Self {
            arcs: vec![(radius.abs() * std::f64::consts::FRAC_PI_2, radius)],
            ..Self::straight([pivot, 0.0])
        }
    }

    /// 与默认直线平行，在 `origin` 处的里程等于它的横坐标。
    fn straight(origin: [f64; 2]) -> Self {
        Self {
            pivot: origin[0],
            origin,
            heading: 0.0,
            arcs: Vec::new(),
        }
    }

    /// 里程 `station` 处的位置和朝向。
    fn at(&self, station: f64) -> ([f64; 2], f64) {
        let ([mut x, mut z], mut heading) = (self.origin, self.heading);
        let mut left = station - self.pivot;
        for &(length, radius) in &self.arcs {
            let along = left.clamp(0.0, length);
            let next = heading + along / radius;
            x += radius * (libm::sin(next) - libm::sin(heading));
            z += radius * (libm::cos(heading) - libm::cos(next));
            heading = next;
            if left <= length {
                left = left.min(0.0);
                break;
            }
            left -= length;
        }
        (
            [x + left * libm::cos(heading), z + left * libm::sin(heading)],
            heading,
        )
    }

    /// 从 `start` 到 `end` 的一段。
    fn program(&self, start: f64, end: f64) -> lfre::RoadEditingCurveProgram {
        let point = |station: f64| {
            let [x, z] = self.at(station).0;
            lfre::RoadEditingPoint3::try_new(x, 0.0, z).unwrap()
        };
        let mut pieces = vec![(self.pivot, None)];
        for &(length, radius) in &self.arcs {
            pieces.push((pieces.last().unwrap().0 + length, Some(radius)));
        }
        pieces.push((f64::INFINITY, None));
        let (mut segments, mut tangent) = (Vec::new(), None);
        let mut from = start;
        for (until, radius) in pieces {
            let to = until.min(end);
            if to <= from {
                continue;
            }
            segments.push(match radius {
                Some(radius) => {
                    if segments.is_empty() {
                        let (sin, cos) = libm::sincos(self.at(from).1);
                        tangent = Some([cos, sin]);
                    }
                    lfre::RoadEditingCurveSegment::circular_arc(to - from, -radius, 0.0).unwrap()
                }
                None => lfre::RoadEditingCurveSegment::line(point(to)),
            });
            from = to;
        }
        lfre::RoadEditingCurveProgram::try_new_with_tangent(point(start), segments, tangent)
            .unwrap()
    }
}

fn compile(layout: Layout) -> Arc<SharedNetworkRevision> {
    let pocket = f64::from(layout.pocket_mm()) / 1_000.0;
    let inside = pocket > 0.0;
    // 左转在路口内的终点。东侧直行与它同处驶出。
    let turned = if inside { pocket + 8.0 } else { 20.0 };

    let stop = f64::from(STOP_MM) / 1_000.0;
    let short = layout == Layout::ShortGap;
    let queue = short || layout == Layout::ExitQueue;
    let mut roads = vec![
        ("s-in", -stop, 0.0),
        ("n-in", -stop, 0.0),
        ("e-in", turned - 20.0 - stop, turned - 20.0),
        ("s-left-out", turned, turned + 40.0),
        ("s-thru-out", 20.0, 60.0),
        ("n-left-out", turned, turned + 40.0),
        ("n-thru-out", 20.0, 60.0),
        ("n-right-out", 20.0, 60.0),
    ];
    if queue {
        roads.push(("far-out", turned + 60.0, turned + 100.0));
    }
    let turns: Vec<(&str, f64, f64)> = [
        ("s-thru", 0.0, 20.0),
        ("n-thru", 0.0, 20.0),
        ("n-right", 0.0, 20.0),
        ("e-thru", turned - 20.0, turned),
    ]
    .into_iter()
    .chain(queue.then_some(("far", turned + 40.0, turned + 60.0)))
    .chain(if inside {
        vec![
            ("s-pocket", 0.0, pocket),
            ("s-left", pocket, turned),
            ("n-pocket", 0.0, pocket),
            ("n-left", pocket, turned),
        ]
    } else {
        vec![("s-left", 0.0, 20.0), ("n-left", 0.0, 20.0)]
    })
    .collect();
    let (south, north): (&[&str], &[&str]) = if inside {
        (
            &["s-in", "s-pocket", "s-left", "s-left-out"],
            &["n-in", "n-pocket", "n-left", "n-left-out"],
        )
    } else {
        (
            &["s-in", "s-left", "s-left-out"],
            &["n-in", "n-left", "n-left-out"],
        )
    };
    // 停止线上的每条机动都要有 Gate；左转在路口内等候时，它的第一道 Gate 不要求资源。
    let waits: &[u32] = if inside { &[0, 1] } else { &[0] };
    let mut paths = vec![
        path("s-left-path", south, waits),
        path("n-left-path", north, waits),
        path("s-thru-path", &["s-in", "s-thru", "s-thru-out"], &[0]),
        path("n-thru-path", &["n-in", "n-thru", "n-thru-out"], &[0]),
        Path {
            red: true,
            ..path("n-right-path", &["n-in", "n-right", "n-right-out"], &[0])
        },
        path("e-thru-path", &["e-in", "e-thru", "n-left-out"], &[0]),
    ];
    if queue {
        paths.push(path("far-path", &["n-left-out", "far", "far-out"], &[0]));
    }
    // 左转在路口内等候时，冲突段落在等候处之后的那一段上。
    let turning = if short {
        ((2, 0.1), (2, 0.2))
    } else if inside {
        ((2, 2.0), (2, 6.0))
    } else {
        ((1, 4.0), (1, 6.0))
    };
    let crossing = if short {
        ((1, 0.1), (1, 0.2))
    } else {
        ((1, 8.0), (1, 12.0))
    };
    let mut streams = vec![
        stream(
            "s-left-a",
            "s-left-path",
            "south-zone",
            turning,
            &["n-thru-a"],
        ),
        stream("n-thru-a", "n-thru-path", "south-zone", crossing, &[]),
        stream(
            "n-left-a",
            "n-left-path",
            "north-zone",
            turning,
            &["s-thru-a"],
        ),
        stream("s-thru-a", "s-thru-path", "north-zone", crossing, &[]),
        stream(
            "e-thru-a",
            "e-thru-path",
            "east-zone",
            if short {
                ((1, 0.1), (1, 0.2))
            } else {
                ((1, 2.0), (1, 6.0))
            },
            &[],
        ),
        stream(
            "e-thru-b",
            "e-thru-path",
            "east-zone",
            if short {
                ((1, 0.12), (1, 0.22))
            } else {
                ((1, 2.4), (1, 16.5))
            },
            &[],
        ),
    ];
    if layout == Layout::MutualHeads {
        streams.push(stream(
            "s-thru-c",
            "s-thru-path",
            "extra-zone",
            ((1, 13.0), (1, 16.0)),
            &["n-left-c"],
        ));
        streams.push(stream(
            "n-left-c",
            "n-left-path",
            "extra-zone",
            ((1, 13.0), (1, 16.0)),
            &[],
        ));
    }
    if queue {
        streams.push(stream(
            "far-a",
            "far-path",
            "far-zone",
            crossing,
            &["n-thru-b"],
        ));
        streams.push(stream(
            "n-thru-b",
            "n-thru-path",
            "far-zone",
            if short {
                ((1, 0.5), (1, 0.6))
            } else {
                ((1, 13.0), (1, 16.0))
            },
            &[],
        ));
    }
    if short {
        streams.push(stream(
            "s-left-p",
            "s-left-path",
            "pocket-zone",
            ((1, 0.1), (1, 0.2)),
            &[],
        ));
        streams.push(stream(
            "n-thru-p",
            "n-thru-path",
            "pocket-zone",
            ((1, 0.3), (1, 0.4)),
            &["s-left-p"],
        ));
    }
    if layout == Layout::Deep {
        streams.push(stream(
            "s-left-p",
            "s-left-path",
            "pocket-zone",
            ((1, 1.0), (1, 3.0)),
            &[],
        ));
        streams.push(stream(
            "s-left-q",
            "s-left-path",
            "pocket-zone",
            ((1, 1.4), (1, 3.4)),
            &[],
        ));
    }
    compile_module(module(Network {
        roads,
        links: Vec::new(),
        turns,
        paths,
        streams,
        gap_ms: if short { (1_000, 0) } else { (8_000, 500) },
        profiles: vec![CAR],
        parking: Vec::new(),
        curves: [
            "s-pocket",
            "s-left",
            "s-left-out",
            "n-pocket",
            "n-left",
            "n-left-out",
            "e-in",
            "e-thru",
            "far",
            "far-out",
        ]
        .map(|key| (key, Curve::turn(0.0, TURN_M)))
        .into_iter()
        .chain(["n-right", "n-right-out"].map(|key| (key, Curve::turn(0.0, -TURN_M))))
        .collect(),
    }))
}

fn module(network: Network) -> lfre::RoadEditingSourceModule {
    module_for_width(network, None)
}

fn module_for_width(network: Network, width: Option<u32>) -> lfre::RoadEditingSourceModule {
    module_for_widths(network, width, &[])
}

fn geometry(profile: &Profile) -> laneflow_compiler::RoadVehicleGeometryInput {
    let laneflow_compiler::RoadVehicleGeometryInput::RigidTwoAxle(shape) =
        laneflow_synth_generator::PASSENGER_CAR_GEOMETRY
    else {
        unreachable!()
    };
    laneflow_compiler::RoadVehicleGeometryInput::RigidTwoAxle(
        laneflow_compiler::RigidTwoAxleGeometryInput {
            width_m: profile.width_m,
            ..shape
        },
    )
}
fn checked_profiles(profiles: &[Profile]) -> laneflow_synth_generator::test_profiles::Profiles {
    // 该测试 DSL 用输入位置作为车型序号，先按 LFPS 排好标识再赋值。
    let mut keys = (0..profiles.len())
        .map(|index| {
            if index == 0 {
                "car".to_owned()
            } else {
                format!("car-{index}")
            }
        })
        .collect::<Vec<_>>();
    keys.sort_by_key(|key| {
        laneflow_compiler::derive_canonical_stable_id_v1(EntityKind::VehicleProfile, NAMESPACE, key)
            .unwrap()
    });
    let rows = profiles
        .iter()
        .zip(&keys)
        .map(|(profile, key)| laneflow_compiler::VehicleProfileInput {
            vehicle_profile_key: key,
            participant_class: laneflow_compiler::ParticipantClassReference::local("road-user"),
            geometry: geometry(profile),
            iidm: laneflow_compiler::IidmVehicleProfileInput {
                length_meters: profile.length_m,
                desired_speed_meters_per_second: 13.0,
                min_gap_meters: profile.min_gap_m,
                time_headway_seconds: 1.5,
                max_acceleration_meters_per_second_squared: profile.max_accel,
                comfortable_deceleration_meters_per_second_squared: 2.0,
                emergency_deceleration_meters_per_second_squared: 4.0,
            },
        })
        .collect::<Vec<_>>();
    laneflow_synth_generator::test_profiles::compile(NAMESPACE, &rows)
}
fn module_for_widths(
    network: Network,
    width: Option<u32>,
    overrides: &[(&str, u32)],
) -> lfre::RoadEditingSourceModule {
    module_with_classes(network, width, overrides, false)
}
fn module_with_classes(
    network: Network,
    width: Option<u32>,
    overrides: &[(&str, u32)],
    with_idle: bool,
) -> lfre::RoadEditingSourceModule {
    module_with_options(
        network,
        ModuleOptions {
            width,
            overrides,
            with_idle,
            ..ModuleOptions::default()
        },
    )
}

struct ModuleOptions<'a> {
    width: Option<u32>,
    overrides: &'a [(&'a str, u32)],
    with_idle: bool,
    offset_ms: u64,
    phases: &'a [(&'a str, SignalAspect, u64)],
    proof: Option<lfre::PassageProof>,
    /// 在指定路段右侧添加一条允许双向横移的相邻车道。
    adjacent_lane: Option<(&'a str, &'a str)>,
}

impl Default for ModuleOptions<'_> {
    fn default() -> Self {
        Self {
            width: None,
            overrides: &[],
            with_idle: false,
            offset_ms: 0,
            phases: &[("red", SignalAspect::Red, 1000)],
            proof: None,
            adjacent_lane: None,
        }
    }
}

fn module_with_options(
    network: Network,
    options: ModuleOptions<'_>,
) -> lfre::RoadEditingSourceModule {
    let ModuleOptions {
        width,
        overrides,
        with_idle,
        offset_ms,
        phases,
        proof,
        adjacent_lane,
    } = options;
    let Network {
        roads,
        links,
        turns,
        paths,
        streams,
        gap_ms,
        profiles,
        parking,
        curves,
    } = network;
    let limits = CompileProfile::single_network_10k_stable_entities();
    // 本组场景要求路网恰好覆盖用例选定的全部车体，包括跨多条边的长车。

    let mut design = profiles
        .iter()
        .map(|p| lfre::vehicle_road_design(p.length_m, geometry(p)).unwrap())
        .reduce(lfre::NetworkVehicleDesign::union)
        .unwrap();
    if paths.iter().any(|p| p.length_mm.is_some()) {
        // 仅净空夹具允许比实际测试车更短的车体。
        design = design.union(lfre::NetworkVehicleDesign::PASSENGER);
    }
    if let Some(width) = width {
        design.default_vehicle.width_mm = width;
    }
    let header = lfre::RoadEditingModuleHeader::try_new(
        design,
        NAMESPACE,
        "held-approach.lfre",
        Vec::new(),
        lfre::RoadEditingProvenance::direct("held approach fixture").unwrap(),
    )
    .unwrap();
    let mut coverage = design.author_coverage();
    let header = if let Some(proof) = proof {
        coverage.origin = lfre::PassageOrigin::Tool;
        header.with_passage_proof(proof)
    } else {
        header
    };
    let mut module = lfre::RoadEditingSourceModuleBuilder::new(
        header,
        GeometryAccuracyProfile::Balanced5Cm,
        GeometryDirectionProfile::Balanced2Deg,
        &limits,
    )
    .unwrap();
    let mut declare = |declaration| {
        module.add_declaration(declaration).unwrap();
    };
    use lfre::RoadEditingDeclaration as D;
    let edge = |key: &str| lfre::LaneEdgeReference::local(key).unwrap();
    let scoped = |owners: &[&str]| {
        owners
            .iter()
            .map(|key| (*key).to_owned())
            .collect::<Vec<_>>()
    };
    let junction = lfre::JunctionReference::local(JUNCTION).unwrap();
    let line = |key: &str, start: f64, end: f64| {
        let curve = curves.iter().find(|(curved, _)| *curved == key);
        curve
            .map_or(Curve::straight([0.0, 0.0]), |(_, curve)| curve.clone())
            .program(start, end)
    };
    let mut zones: Vec<&str> = streams.iter().map(|stream| stream.zone).collect();
    zones.sort_unstable();
    zones.dedup();

    declare(D::CanonicalFrame(
        lfre::CanonicalFrameInput::try_new("frame-main").unwrap(),
    ));
    let red_group = lfre::SignalGroupReference::local("red-group").unwrap();
    if paths.iter().any(|path| path.red) {
        declare(D::SignalGroup(
            lfre::SignalGroupInput::try_new("red-group").unwrap(),
        ));
        declare(D::SignalController(
            lfre::SignalControllerInput::try_new(
                "red-controller",
                offset_ms,
                vec![red_group.clone()],
                phases
                    .iter()
                    .map(|(key, _, _)| {
                        lfre::SignalPhaseReference::owner_scoped(scoped(&["red-controller"]), *key)
                            .unwrap()
                    })
                    .collect(),
            )
            .unwrap(),
        ));
        for &(key, aspect, duration) in phases {
            declare(D::SignalPhase(
                lfre::SignalPhaseInput::try_new(
                    key,
                    duration,
                    vec![
                        lfre::RoadEditingSignalPhaseState::try_new(red_group.clone(), aspect)
                            .unwrap(),
                    ],
                    lfre::SignalControllerReference::local("red-controller").unwrap(),
                )
                .unwrap(),
            ));
        }
    }
    for (key, start, end) in &turns {
        declare(D::LaneEdge(
            lfre::LaneEdgeInput::try_new(
                *key,
                end - start,
                Vec::new(),
                Some(line(key, *start, *end)),
            )
            .unwrap(),
        ));
    }
    declare(D::Junction(
        lfre::JunctionInput::try_new(
            JUNCTION,
            roads
                .iter()
                .filter(|(key, ..)| paths.iter().any(|path| path.edges.contains(key)))
                .map(|(key, ..)| edge(key))
                .collect(),
            turns.iter().map(|(key, ..)| edge(key)).collect(),
        )
        .unwrap(),
    ));
    let zone_reference =
        |key: &str| lfre::ConflictZoneReference::owner_scoped(scoped(&[JUNCTION]), key).unwrap();
    for zone in &zones {
        declare(D::ConflictZone(
            lfre::ConflictZoneInput::try_new(*zone, junction.clone()).unwrap(),
        ));
    }
    let path_reference = |key: &str| {
        let movement = key.replace("-path", "-move");
        lfre::ManeuverPathReference::owner_scoped(scoped(&[JUNCTION, &movement]), key).unwrap()
    };
    let mut stops = std::collections::BTreeSet::new();
    let mut policy_gates = Vec::new();
    for path in &paths {
        let movement = path.key.replace("-path", "-move");
        let [first, internal @ .., last] = path.edges else {
            unreachable!()
        };
        declare(D::Movement(
            lfre::MovementInput::try_new(&movement, junction.clone(), *first, *last).unwrap(),
        ));
        let mut maneuver = lfre::ManeuverPathInput::try_new(
            path.key,
            lfre::MovementReference::owner_scoped(scoped(&[JUNCTION]), &movement).unwrap(),
            edge(first),
            internal.iter().map(|key| edge(key)).collect(),
            edge(last),
        )
        .unwrap();
        if path.width_mm.is_some() || path.length_mm.is_some() {
            maneuver = maneuver.with_design_vehicle(lfre::DesignVehicle {
                width_mm: path.width_mm.unwrap_or(design.default_vehicle.width_mm),
                length_mm: path.length_mm.unwrap_or(design.default_vehicle.length_mm),
                ..design.default_vehicle
            });
        }
        declare(D::ManeuverPath(maneuver));
        for &transition in path.gates {
            let before = path.edges[transition as usize];
            let stop_key = format!("{before}-stop");
            if stops.insert(before) {
                declare(D::StopLine(
                    lfre::StopLineInput::try_new(&stop_key, edge(before)).unwrap(),
                ));
            }
            let gate = format!("{}-{transition}", path.key.replace("-path", "-gate"));
            declare(D::ManeuverGate(
                lfre::ManeuverGateInput::try_new(
                    &gate,
                    path_reference(path.key),
                    transition,
                    lfre::StopLineReference::local(&stop_key).unwrap(),
                    if path.red {
                        lfre::RoadEditingSignalControl::SignalGroup(red_group.clone())
                    } else {
                        lfre::RoadEditingSignalControl::None
                    },
                )
                .unwrap(),
            ));
            policy_gates.push(
                lfre::PolicyGateRuleInput::try_new(
                    &gate,
                    lfre::ManeuverGateReference::owner_scoped(
                        scoped(&[JUNCTION, &movement, path.key]),
                        &gate,
                    )
                    .unwrap(),
                    None,
                    if path.red {
                        laneflow_compiler::GateInterpretation::PermissiveGroup
                    } else {
                        laneflow_compiler::GateInterpretation::Uncontrolled
                    },
                    path.prohibition,
                    vec![],
                )
                .unwrap(),
            );
        }
    }
    let stream_reference = |key: &str| {
        lfre::ParticipantStreamReference::owner_scoped(scoped(&[JUNCTION]), key).unwrap()
    };
    for stream in &streams {
        declare(D::ParticipantStream(
            lfre::ParticipantStreamInput::try_new(
                stream.key,
                junction.clone(),
                path_reference(stream.path),
                vec![lfre::ConflictPassageInput::new(
                    coverage,
                    zone_reference(stream.zone),
                    lfre::PathAnchorInput::interior(stream.entry.0, stream.entry.1).unwrap(),
                    lfre::PathAnchorInput::interior(stream.exit.0, stream.exit.1).unwrap(),
                )],
            )
            .unwrap(),
        ));
    }
    let mut road_user = lfre::ParticipantClassInput::try_new("road-user").unwrap();
    if with_idle {
        declare(D::ParticipantClass(
            lfre::ParticipantClassInput::try_new("ancestor").unwrap(),
        ));
        declare(D::ParticipantClass(
            lfre::ParticipantClassInput::try_new("idle-class").unwrap(),
        ));
        road_user =
            road_user.with_extends(lfre::ParticipantClassReference::local("ancestor").unwrap());
    }
    declare(D::ParticipantClass(road_user));
    if !parking.is_empty() {
        let anchors: Vec<_> = parking
            .iter()
            .map(|(road, station_m)| {
                lfre::ParkingLaneAnchor::try_new(edge(road), *station_m).unwrap()
            })
            .collect();
        declare(D::ParkingFacility(
            lfre::ParkingFacilityInput::try_new("parking")
                .unwrap()
                .with_virtual_capacity(4, anchors.clone(), anchors),
        ));
    }
    let mut gap_keys = vec!["gap"];
    gap_keys.extend(streams.iter().map(|s| s.gap_profile));
    gap_keys.sort_unstable();
    gap_keys.dedup();
    let mut evidence = Vec::new();
    if streams.iter().any(|s| s.borrowed) {
        evidence.push(
            lfre::PolicyEvidenceInput::try_new(
                "fixture-turn",
                laneflow_static_network::borrowed_turn_fixtures::STRAIGHT_DECLARATION,
                None,
            )
            .unwrap(),
        );
    }
    declare(D::RightOfWayPolicySet(
        lfre::RightOfWayPolicySetInput::try_new(
            "held-policy",
            laneflow_compiler::RegulationIdentity::try_new("engineering", "fixture-1")
                .unwrap()
                .with_source("repository:runtime-fixture-1")
                .unwrap(),
            evidence,
            gap_keys
                .into_iter()
                .map(|key| {
                    lfre::PolicyGapProfileInput::try_new(key, "fixture-1", gap_ms.0, gap_ms.1, 0)
                        .unwrap()
                })
                .collect(),
            streams
                .iter()
                .flat_map(|stream| {
                    // 东侧直行与左转名次相同，先等候的一方先取得出口。
                    let priority = stream.priority.unwrap_or_else(|| {
                        i32::from(stream.yields.is_empty() && stream.path != "e-thru-path")
                    });
                    let default = (stream.key.to_owned(), None, priority);
                    let idle = stream.idle_priority.map(|priority| {
                        (
                            format!("{}-idle", stream.key),
                            Some(vec![
                                lfre::ParticipantClassReference::local("idle-class").unwrap(),
                            ]),
                            priority,
                        )
                    });
                    std::iter::once(default)
                        .chain(idle)
                        .map(move |(key, classes, priority)| {
                            lfre::PolicyStreamRuleInput::try_new(
                                key,
                                stream_reference(stream.key),
                                classes,
                                priority,
                                stream
                                    .yields
                                    .iter()
                                    .map(|key| stream_reference(key))
                                    .collect(),
                                (!stream.yields.is_empty()).then(|| stream.gap_profile.to_owned()),
                                if stream.borrowed {
                                    vec!["fixture-turn".to_owned()]
                                } else {
                                    vec![]
                                },
                            )
                            .unwrap()
                        })
                })
                .collect(),
            policy_gates,
        )
        .unwrap(),
    ));
    for (key, start, end) in roads {
        let next = links
            .iter()
            .filter(|(from, _)| *from == key)
            .map(|(_, to)| lfre::LaneEdgeReference::local(*to).unwrap())
            .collect();
        let section_design =
            overrides
                .iter()
                .find(|(name, _)| *name == key)
                .map(|&(_, width_mm)| lfre::DesignVehicle {
                    width_mm,
                    ..design.default_vehicle
                });
        add_road(
            &mut module,
            key,
            // 夹具默认一秒走完一条边。长距离搜索用的直路仍须遵守编制限速。
            (end - start).min(f64::from(laneflow_static_contract::MAX_SPEED_MM_S) / 1_000.0),
            next,
            line(key, start, end),
            section_design,
            adjacent_lane
                .filter(|&(road, _)| road == key)
                .map(|(_, side)| side),
        );
    }
    for (index, zone) in zones.iter().enumerate() {
        let shift = 20.0 * index as f64;
        module
            .add_conflict_zone_region(
                lfre::ConflictZoneRegionInput::try_new(
                    zone_reference(zone),
                    lfre::CanonicalFrameReference::local("frame-main").unwrap(),
                    -1.0,
                    1.0,
                    [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)]
                        .into_iter()
                        .map(|(x, z)| lfre::RoadEditingPoint2::try_new(x + shift, z).unwrap())
                        .collect(),
                )
                .unwrap(),
            )
            .unwrap();
    }
    module.finish().unwrap()
}

fn compile_module(module: lfre::RoadEditingSourceModule) -> Arc<SharedNetworkRevision> {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let source = lfre::RoadEditingSourceWriter::new(&limits)
        .write(module)
        .unwrap();
    build(source.as_bytes(), limits)
}

fn add_road(
    module: &mut lfre::RoadEditingSourceModuleBuilder<'_>,
    key: &str,
    speed_m_s: f64,
    next: Vec<lfre::LaneEdgeReference>,
    geometry: lfre::RoadEditingCurveProgram,
    section_design: Option<lfre::DesignVehicle>,
    adjacent_lane: Option<&str>,
) {
    use lfre::RoadEditingDeclaration as D;
    let alignment = format!("{key}-alignment");
    let corridor_key = format!("{key}-corridor");
    let corridor = lfre::RoadCorridorReference::local(&corridor_key).unwrap();
    let section =
        lfre::RoadSectionReference::owner_scoped(vec![corridor_key.clone()], "section").unwrap();
    let lane = lfre::AuthoringLaneReference::owner_scoped(
        vec![corridor_key.clone(), "section".into()],
        "lane",
    )
    .unwrap();

    let mut lanes = vec![lane.clone()];
    let mut boundaries = Vec::new();
    let mut corridor_input = lfre::RoadCorridorInput::try_new(
        &corridor_key,
        lfre::RoadAlignmentReference::try_new(&alignment).unwrap(),
        0.0,
        lfre::RoadEditingStationEnd::AlignmentEnd,
        section.clone(),
        lane.clone(),
        vec![lfre::RoadEditingCorridorElement::RoadSection(
            section.clone(),
        )],
    )
    .unwrap();
    if adjacent_lane.is_some() {
        use lfre::*;
        let right = AuthoringLaneReference::owner_scoped(
            vec![corridor_key.clone(), "section".into()],
            "other",
        )
        .unwrap();
        let boundary = BoundaryExtentInput {
            left: BoundaryMemberInput::AuthoringLane(lane.clone()),
            right: BoundaryMemberInput::AuthoringLane(right.clone()),
            kind: BoundaryExtentKind::Rule,
            local_key: "mark".into(),
            low: BoundaryStation::CorridorEndpoint,
            high: BoundaryStation::CorridorEndpoint,
            payload: Some(BoundaryPayloadInput::CrossingRule {
                directions: 3,
                effect: 1,
            }),
            canvas_selection: None,
        };
        lanes.push(right);
        boundaries.push(boundary);
        corridor_input = corridor_input.with_cross_section(CrossSectionCoverage::Complete, vec![]);
    }
    let mut section_input =
        lfre::RoadSectionInput::try_new("section", "motorLane", lanes, corridor)
            .unwrap()
            .with_boundary_extents(boundaries);
    if let Some(design) = section_design {
        section_input = section_input.with_design_vehicle(design);
    }
    module
        .add_alignment(
            lfre::RoadAlignmentInput::try_new(
                &alignment,
                lfre::CanonicalFrameReference::local("frame-main").unwrap(),
                geometry,
            )
            .unwrap(),
        )
        .unwrap()
        .add_declaration(D::RoadCorridor(corridor_input))
        .unwrap()
        .add_declaration(D::RoadSection(section_input))
        .unwrap();
    let mut add_lane = |name, edge: &str, successors| {
        let mut input = lfre::AuthoringLaneInput::try_new(
            name,
            lfre::LaneEdgeReference::local(edge).unwrap(),
            lfre::RoadEditingLaneDirection::Forward,
            lfre::LinearWidthProfile::try_new(3.5, 3.5).unwrap(),
            None,
            section.clone(),
        )
        .unwrap();
        if adjacent_lane.is_some() {
            input = input.with_wheel_support(Some(true));
        }
        module
            .add_declaration(D::AuthoringLane(input))
            .unwrap()
            .add_declaration(D::LaneEdge(
                lfre::LaneEdgeInput::try_new(edge, speed_m_s, successors, None).unwrap(),
            ))
            .unwrap();
    };
    add_lane("lane", key, next);
    if let Some(side) = adjacent_lane {
        add_lane("other", side, vec![]);
    }
}

fn build(source: &[u8], limits: CompileProfile) -> Arc<SharedNetworkRevision> {
    build_artifacts(
        source,
        limits,
        PortableDiffBase::Genesis,
        SpatialBuildOption::Omit,
    )
    .0
}

fn build_artifacts(
    source: &[u8],
    limits: CompileProfile,
    base: PortableDiffBase<'_>,
    spatial: SpatialBuildOption,
) -> (Arc<SharedNetworkRevision>, Vec<u8>, Vec<u8>) {
    let input = lfre::RoadEditingModuleInput::try_new("held-approach.lfre", source, None).unwrap();
    let mut unit = CompilationUnitBuilder::new(limits);
    unit.add_road_editing_module(input).unwrap();
    let output = Compiler::new()
        .compile(unit.build().unwrap())
        .unwrap_or_else(|bundle| {
            panic!(
                "{:?}",
                bundle
                    .diagnostics()
                    .iter()
                    .map(|diagnostic| (diagnostic.code(), diagnostic.payload()))
                    .collect::<Vec<_>>()
            )
        });
    let candidate = emit_portable_candidate(
        &output,
        &PortableEmissionProvenance::try_new("laneflow-held-approach-v1").unwrap(),
        FormatLimits::HARD,
        base,
    )
    .unwrap();
    let checked = check_post_emission_bundle(
        candidate.canonical_artifact().bytes(),
        candidate.source_map().bytes(),
        candidate.semantic_diff().bytes(),
        candidate.expected_semantic_diff_base(),
        FormatLimits::HARD,
    )
    .unwrap();
    let revision = build_shared_network_revision(
        checked.canonical_network_input(),
        SharedNetworkBuildOptions::new(
            spatial,
            SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024),
        ),
    )
    .unwrap();
    (
        revision,
        candidate.canonical_artifact().bytes().to_vec(),
        candidate.semantic_diff().bytes().to_vec(),
    )
}

/// 一辆车：路线、车头里程和速度。
type Car = (&'static str, u32, u32);

struct Scene<L = Layout> {
    world: TrafficWorld,
    layout: L,
    cars: Vec<Placed>,
}

struct Placed {
    vehicle: VehicleHandle,
    /// 路线上各路段起点的里程。
    stations: Vec<u32>,
}

fn route_edges(layout: Layout, route: &str) -> Vec<&'static str> {
    let left = |side: [&'static str; 4]| {
        let skip = usize::from(layout.pocket_mm() == 0);
        side.into_iter()
            .enumerate()
            .filter(move |(at, _)| skip == 0 || *at != 1)
            .map(|(_, edge)| edge)
            .collect::<Vec<_>>()
    };
    match route {
        "s-left" => left(["s-in", "s-pocket", "s-left", "s-left-out"]),
        "n-left" => left(["n-in", "n-pocket", "n-left", "n-left-out"]),
        "s-thru" => vec!["s-in", "s-thru", "s-thru-out"],
        "n-thru" => vec!["n-in", "n-thru", "n-thru-out"],
        "n-right" => vec!["n-in", "n-right", "n-right-out"],
        "e-thru" => vec!["e-in", "e-thru", "n-left-out"],
        "e-far" => vec!["e-in", "e-thru", "n-left-out", "far", "far-out"],
        "n-far" => vec!["n-in", "n-pocket", "n-left", "n-left-out", "far", "far-out"],
        other => panic!("unknown route {other}"),
    }
}

impl Scene {
    fn new(layout: Layout, delta_ms: u64, cars: &[Car]) -> Self {
        Self::with_workers(layout, delta_ms, 1, cars)
    }

    fn with_workers(layout: Layout, delta_ms: u64, workers: u32, cars: &[Car]) -> Self {
        let mut scene = Scene::install(network(layout), layout, delta_ms, workers);
        for car in cars {
            let (input, stations) = scene.input(*car);
            let vehicle = scene
                .world
                .state
                .place_existing_active_vehicle(input)
                .unwrap();
            scene.cars.push(Placed { vehicle, stations });
        }
        scene
    }

    fn input(&mut self, (route, front_mm, speed): Car) -> (VehicleSpawnInput, Vec<u32>) {
        self.input_on(&route_edges(self.layout, route), 0, front_mm, speed)
    }
}

impl<L> Scene<L> {
    fn install(
        revision: Arc<SharedNetworkRevision>,
        layout: L,
        delta_ms: u64,
        workers: u32,
    ) -> Self {
        Self::install_profiles(revision, layout, delta_ms, workers, &[CAR])
    }
    fn install_profiles(
        revision: Arc<SharedNetworkRevision>,
        layout: L,
        delta_ms: u64,
        workers: u32,
        inputs: &[Profile],
    ) -> Self {
        Self::install_set(
            revision,
            layout,
            delta_ms,
            workers,
            checked_profiles(inputs),
        )
    }
    fn install_set(
        revision: Arc<SharedNetworkRevision>,
        layout: L,
        delta_ms: u64,
        workers: u32,
        profiles: laneflow_synth_generator::test_profiles::Profiles,
    ) -> Self {
        Self::install_identified(
            revision,
            layout,
            delta_ms,
            workers,
            profiles,
            WorldId::new(1_842),
        )
    }
    fn install_identified(
        revision: Arc<SharedNetworkRevision>,
        layout: L,
        delta_ms: u64,
        workers: u32,
        profiles: laneflow_synth_generator::test_profiles::Profiles,
        world_id: WorldId,
    ) -> Self {
        Self::install_configured(
            revision,
            layout,
            config(delta_ms),
            workers,
            profiles,
            world_id,
        )
    }

    fn install_with_handoffs(
        revision: Arc<SharedNetworkRevision>,
        layout: L,
        inputs: &[Profile],
    ) -> Self {
        let config = config(100).with_handoff_driving(crate::HandoffDrivingConfig {
            curve: crate::ClearanceSpeedCurve::try_new(vec![
                crate::ClearanceSpeedPoint {
                    clearance_mm: 0,
                    speed_mm_s: 1_000,
                },
                crate::ClearanceSpeedPoint {
                    clearance_mm: 100,
                    speed_mm_s: 100_000,
                },
            ])
            .unwrap(),
            max_span_mm: std::num::NonZeroU32::new(3000).unwrap(),
            travel_tolerance_mm: std::num::NonZeroU32::new(5).unwrap(),
        });
        Self::install_configured(
            revision,
            layout,
            config,
            1,
            checked_profiles(inputs),
            WorldId::new(1_842),
        )
    }

    fn install_configured(
        revision: Arc<SharedNetworkRevision>,
        layout: L,
        config: WorldConfig,
        workers: u32,
        profiles: laneflow_synth_generator::test_profiles::Profiles,
        world_id: WorldId,
    ) -> Self {
        let origin = *revision.canonical_origin();
        let policy = RightOfWayPolicySetId::from_untyped(
            derive_canonical_stable_id_v1(
                EntityKind::RightOfWayPolicySet,
                NAMESPACE,
                "held-policy",
            )
            .unwrap(),
        );
        let world = TrafficWorld::install(WorldInstallInput {
            profiles,
            revision,
            config,
            execution: ExecutionConfig::new(std::num::NonZeroU32::new(workers).unwrap()),
            source: CommittedNetworkSource::Published {
                reference: PublishedLfcaReference::new(
                    "fixture://held-approach",
                    origin.canonical_artifact_digest(),
                    origin.canonical_artifact_byte_length(),
                    origin.network_revision(),
                )
                .unwrap(),
            },
            world_id,
            policy_selection: WorldPolicySelection::Pinned(PolicyPin { policy }),
        })
        .unwrap();
        Self {
            world,
            layout,
            cars: Vec::new(),
        }
    }

    fn input_on(
        &mut self,
        route: &[&str],
        profile: u32,
        front_mm: u32,
        speed: u32,
    ) -> (VehicleSpawnInput, Vec<u32>) {
        let identity = self.world.revision();
        let edges: Vec<_> = route
            .iter()
            .map(|key| {
                let stable =
                    derive_canonical_stable_id_v1(EntityKind::LaneEdge, NAMESPACE, key).unwrap();
                identity
                    .identity()
                    .ordinal(LaneEdgeId::from_untyped(stable))
                    .unwrap()
            })
            .collect();
        let lengths = identity.traffic().lane_lengths_millimetres();
        let mut stations = vec![0];
        for edge in &edges {
            stations.push(stations.last().unwrap() + lengths[edge.index()]);
        }
        // 恰在路段交界处的车辆算在前一段的末端，即停在那里的 Gate 前。
        let edge = stations.partition_point(|&at| at < front_mm).max(1) - 1;
        let handle: RouteHandle = self
            .world
            .register_route(RouteRegisterInput::new(edges))
            .unwrap();
        let input = VehicleSpawnInput::new(
            VehicleProfileOrdinal::from_raw(profile),
            handle,
            edge as u32,
            front_mm - stations[edge],
            speed,
        )
        .with_open_entrance();
        (input, stations)
    }

    fn step(&mut self) {
        self.world
            .state
            .workspace
            .frontier_maintenance
            .insertions
            .clear();
        let delta = self.world.config().fixed_delta_time_ms();
        self.world.step(TickInput::new(delta)).unwrap();
    }

    fn front_mm(&self, car: usize) -> u32 {
        let Placed { vehicle, stations } = &self.cars[car];
        let state = self.world.vehicle(*vehicle).unwrap();
        stations[state.route_edge_index() as usize] + state.progress_mm()
    }

    fn speed_mm_s(&self, car: usize) -> u32 {
        self.world
            .vehicle(self.cars[car].vehicle)
            .unwrap()
            .speed_mm_s()
    }

    fn completed(&self, car: usize) -> bool {
        self.world
            .vehicle(self.cars[car].vehicle)
            .is_none_or(|state| state.status() == VehicleStatus::Completed)
    }

    fn all_completed(&self) -> bool {
        (0..self.cars.len()).all(|car| self.completed(car))
    }

    /// 按当前已提交状态判断：从哪个入口距离起不计入。
    fn held_from(&mut self, car: usize) -> u32 {
        self.world.state.ensure_current_occupancy().unwrap();
        let state = self
            .world
            .state
            .vehicle_state(self.cars[car].vehicle)
            .unwrap();
        held_entry_mm(self.world.state.read_view(), (&state).into(), 1e9)
    }

    /// 与正式运行相同，只看证明时窗内能到达的出现记录。
    fn held_within_horizon(&mut self, car: usize) -> bool {
        self.world.state.ensure_current_occupancy().unwrap();
        let read = self.world.state.read_view();
        let state = read.vehicle_state(self.cars[car].vehicle).unwrap();
        let profile = read.binding.profiles.get(state.profile).unwrap();
        let horizon_ms = read.frontier_proof_horizon_ms().unwrap();
        crate::kernel::entry_frontier::held_entry_mm(
            read,
            (&state).into(),
            profile.max_accel(),
            horizon_ms,
        ) != u32::MAX
    }

    fn held(&mut self, car: usize) -> bool {
        self.held_from(car) != u32::MAX
    }

    /// 推进一步，返回这辆车在这一步有没有计入接近记录。
    fn counted_in_step(&mut self, car: usize) -> bool {
        self.step();
        let vehicle = self.cars[car].vehicle;
        self.world
            .state
            .workspace
            .frontier_maintenance
            .insertions
            .iter()
            .any(|(_, owner, _)| *owner == vehicle)
    }

    fn granted(&self, car: usize) -> bool {
        self.world
            .latest_conflict_decisions()
            .iter()
            .any(|decision| {
                decision.vehicle() == self.cars[car].vehicle
                    && decision.outcome() == crate::ConflictDecisionOutcome::Granted
            })
    }

    fn digest(&self) -> String {
        let snapshot = self.world.capture_snapshot().unwrap();
        format!(
            "{:?}",
            crate::deterministic_state_digest(&snapshot).unwrap()
        )
    }
}

fn config(delta_ms: u64) -> WorldConfig {
    WorldConfig::try_new(WorldConfigInput {
        vehicle_capacity: 32,
        route_capacity: 32,
        route_edge_occurrence_capacity: 1_024,
        route_conflict_occurrence_capacity: 1_024,
        fixed_delta_time_ms: delta_ms,
    })
    .unwrap()
}

/// 紧跟在车头位于 `front_mm` 的车后面、恰好留出最小间距时的车头里程。
const fn behind(front_mm: u32) -> u32 {
    front_mm - CAR_MM - MIN_GAP_MM
}

/// 两侧队首都是等候的左转车，后面各跟一辆直行车。
const fn four_cars() -> [Car; 4] {
    [
        ("s-left", STOP_MM, 0),
        ("s-thru", behind(STOP_MM), 0),
        ("n-left", STOP_MM, 0),
        ("n-thru", behind(STOP_MM), 0),
    ]
}

#[test]
fn four_cars_that_block_each_other_clear() {
    let mut scene = Scene::new(Layout::AtStop, 100, &four_cars());
    // 第一拍左转车还没有取得资格，照常计入后面的直行车。
    assert!(!scene.held(1));
    assert!(scene.counted_in_step(1));
    assert!(!scene.granted(0) && !scene.granted(2));
    assert!(scene.held(1) && scene.held(3));
    // 队首自己照常计入。
    assert!(!scene.held(0) && !scene.held(2));
    assert!(!scene.counted_in_step(1));
    assert!(scene.granted(0) && scene.granted(2));
    for _ in 0..600 {
        scene.step();
    }
    assert!(scene.all_completed());
}

/// 一侧队首等候，另一侧有来车使它等下去。
fn waits_for_oncoming(layout: Layout) -> [Car; 2] {
    [("n-left", layout.wait_mm(), 0), ("s-thru", 40_000, 5_000)]
}

#[test]
fn only_approaches_that_a_waiting_vehicle_blocks_are_left_out() {
    use Layout::{AtStop, Deep, Inside};
    let at_stop = waits_for_oncoming(AtStop);
    let deep = waits_for_oncoming(Deep);
    let cases: &[(&str, Layout, Vec<Car>, bool)] = &[
        (
            "静止在等候的前车后面",
            AtStop,
            vec![("n-thru", behind(STOP_MM), 0), at_stop[0], at_stop[1]],
            true,
        ),
        (
            "仍在驶近，来得及停在 Gate 前",
            AtStop,
            vec![("n-thru", 30_000, 8_000), at_stop[0], at_stop[1]],
            true,
        ),
        (
            "驶近，已经停不住",
            AtStop,
            vec![("n-thru", 53_000, 8_000), at_stop[0], at_stop[1]],
            false,
        ),
        (
            "等候处在路口内，中间隔着一辆左转车",
            Inside,
            vec![
                ("n-thru", 30_000, 8_000),
                ("n-left", behind(Inside.wait_mm()), 0),
                ("n-left", Inside.wait_mm(), 0),
                ("s-thru", 40_000, 5_000),
            ],
            true,
        ),
        (
            "前车正在行驶，链上没有等候车辆",
            AtStop,
            vec![("n-thru", 30_000, 5_000), ("n-thru", 45_000, 5_000)],
            false,
        ),
        (
            "前车因红灯停下",
            AtStop,
            vec![
                ("n-thru", behind(STOP_MM), 0),
                ("n-right", STOP_MM, 0),
                ("s-left", STOP_MM, 0),
            ],
            false,
        ),
        (
            "等候车辆的车尾离开了共用车道，还没有让开",
            Inside,
            vec![
                ("n-thru", 50_000, 0),
                ("n-left", Inside.wait_mm(), 0),
                ("s-thru", 40_000, 5_000),
            ],
            true,
        ),
        (
            "等候车辆已经让开",
            Deep,
            vec![("n-thru", 50_000, 0), deep[0], deep[1]],
            false,
        ),
        // 第二辆静止，车尾离开共用车道 0.5 m。它还能前移 6 m，移到那里就让开了。
        (
            "紧跟的静止车辆前面还有空间",
            Deep,
            vec![
                ("n-thru", 52_000, 0),
                ("n-left", 65_000, 0),
                deep[0],
                deep[1],
            ],
            false,
        ),
        // 第二辆只能前移到车尾离开共用车道 0.5 m 处，还没有让开。
        (
            "紧跟的静止车辆前移后仍没有让开",
            Deep,
            vec![
                ("n-thru", 52_000, 0),
                ("n-left", 58_500, 0),
                ("n-left", 71_000, 0),
                deep[0],
                deep[1],
            ],
            true,
        ),
    ];
    for (name, layout, cars, held) in cases {
        let mut scene = Scene::new(*layout, 4, cars);
        assert!(!scene.held(0), "{name}: 还没有车辆在等候");
        scene.step();
        assert_eq!(scene.held(0), *held, "{name}");
    }
}

#[test]
fn an_approach_is_left_out_only_beyond_the_gate_it_cannot_pass() {
    let layout = Layout::Deep;
    let mut scene = Scene::new(
        layout,
        4,
        &[
            ("s-left", 58_000, 0),
            ("s-left", layout.wait_mm(), 0),
            ("n-thru", 40_000, 5_000),
        ],
    );
    scene.step();
    // 后车还能越过停止线，驶到等候车辆后面。停止线之后的冲突区照常计入，等候处之后的不计入。
    let main_entry = layout.wait_mm() + 2_000 - scene.front_mm(0);
    assert_eq!(scene.held_from(0), main_entry);
}

#[test]
fn heads_that_wait_for_each_other_stay_counted() {
    let mut scene = Scene::new(
        Layout::MutualHeads,
        100,
        &[("s-thru", STOP_MM, 0), ("n-left", STOP_MM, 0)],
    );
    for _ in 0..600 {
        scene.step();
        assert!(!scene.held(0) && !scene.held(1));
    }
    assert_eq!((scene.front_mm(0), scene.front_mm(1)), (STOP_MM, STOP_MM));
}

#[test]
fn a_vehicle_that_keeps_its_reservation_stays_counted() {
    // 出口通向的 Gate 在 120 m 处，队尾的车尾在 83 m 处。东侧来车清空冲突区所需的位置加上
    // 最小间距恰好也是 83 m。
    let mut cars = vec![("e-far", STOP_MM, 0)];
    cars.extend((0..6).map(|at| ("e-far", 120_000 - at * (CAR_MM + MIN_GAP_MM), 0)));
    // 北侧直行停在红灯前的右转车后面，一直计入，使出口的队首等下去。
    cars.extend([("n-right", STOP_MM, 0), ("n-thru", behind(STOP_MM), 0)]);
    let mut scene = Scene::new(Layout::ExitQueue, 100, &cars);
    let mut granted = false;
    for _ in 0..400 {
        scene.step();
        granted |= scene.granted(0);
    }
    assert!(granted);
    assert_eq!(scene.speed_mm_s(0), 0);
    // 停车时比所需位置差几毫米，车尾没有清空，reservation 还在。
    let front = scene.front_mm(0);
    assert!((80_990..81_000).contains(&front), "{front}");
    let vehicle = scene.cars[0].vehicle;
    assert!(scene.world.conflict_reservation(vehicle).is_some());
    let state = scene.world.state.vehicle_state(vehicle).unwrap();
    scene.world.state.ensure_current_occupancy().unwrap();
    let read = scene.world.state.read_view();
    assert!(farthest(read, (&state).into(), 1_000_000).is_some_and(|farthest| farthest.at_rest));
    assert!(!scene.held(0));
}

/// 南侧左转排队，从路口内的等候处一直排到停止线后面，队尾停在停止线上，它与前车的净距
/// 比最小间距多 `margin_mm`。北侧直行让南侧左转，南侧队首又让北侧直行。
fn queue_from_the_pocket_to_the_stop_line(margin_mm: u32) -> Vec<Car> {
    let mut cars: Vec<Car> = vec![("s-left", STOP_MM, 0), ("n-thru", STOP_MM, 0)];
    cars.push(("s-left", STOP_MM + MIN_GAP_MM + margin_mm + CAR_MM, 0));
    let head = Layout::ShortGap.wait_mm();
    let ahead = if margin_mm < 1_000 { 17 } else { 16 };
    cars.extend((0..ahead).map(|at| ("s-left", head - at * 5_500, 0)));
    cars
}

#[test]
fn a_vehicle_at_rest_is_left_out_whatever_margin_remains_and_however_short_the_horizon() {
    // 停止线后的冲突区到 0.2 m 为止，清空它须前进 4.7 m；差 1 mm 也得不到下游空间。
    for (delta_ms, margin_mm, held) in [
        (4, 0, true),
        (4, 2, true),
        (4, 500, true),
        (4, 4_699, true),
        (4, 4_700, false),
        (100, 0, true),
        (100, 2, true),
        (100, 500, true),
        (100, 4_699, true),
        (100, 4_700, false),
    ] {
        let cars = queue_from_the_pocket_to_the_stop_line(margin_mm);
        let mut scene = Scene::new(Layout::ShortGap, delta_ms, &cars);
        scene.step();
        assert_eq!(
            scene.held_within_horizon(0),
            held,
            "{delta_ms} ms, {margin_mm} mm"
        );
    }
    for margin_mm in [0, 1] {
        let cars = queue_from_the_pocket_to_the_stop_line(margin_mm);
        let mut scene = Scene::new(Layout::ShortGap, 100, &cars);
        for _ in 0..2_000 {
            scene.step();
        }
        assert!(scene.all_completed(), "{margin_mm} mm");
    }
}

/// 间距不足最小间距的后车，最远前进距离不小于前车的。
#[test]
fn a_tight_queue_does_not_shorten_the_farthest_position() {
    let head = Layout::ShortGap.wait_mm();
    let mut scene = Scene::new(
        Layout::ShortGap,
        4,
        &[
            ("s-left", head, 0),
            ("n-thru", 50_000, 13_000),
            ("s-left", head - 10_000, 0),
            ("s-left", head - 14_600, 0),
            ("s-left", head - 19_200, 0),
        ],
    );
    scene.step();
    scene.world.state.ensure_current_occupancy().unwrap();
    let read = scene.world.state.read_view();
    // 第一辆后车还能前进 3.5 m，本拍已经起步。
    let travel: Vec<_> = scene.cars[2..]
        .iter()
        .map(|car| {
            let state = read.vehicle_state(car.vehicle).unwrap();
            let far = farthest(read, (&state).into(), 100_000).unwrap();
            far.travel_mm + i64::from(state.progress_mm)
        })
        .collect();
    let front = |at: usize| i64::from(scene.front_mm(at) - STOP_MM);
    let first = travel[0] - front(2);
    assert!((3_490..=3_500).contains(&first), "{first}");
    assert_eq!(travel[1] - front(3), first);
    assert_eq!(travel[2] - front(4), first);
}

/// 停稳判据与正式运动计算逐一比对：前车不动时，后车本拍是否起步。
#[test]
fn the_at_rest_test_agrees_with_the_motion_kernel() {
    let mut beyond_tolerance = 0;
    for delta_ms in [4, 10, 40, 100, 250, 1_000] {
        let delta_s = delta_ms as f32 / 1_000.0;
        for slack_mm in 0..80 {
            let mut scene = Scene::new(
                Layout::AtStop,
                delta_ms,
                &[
                    ("e-thru", behind(40_000) - slack_mm, 0),
                    ("e-thru", 40_000, 0),
                ],
            );
            scene.world.state.ensure_current_occupancy().unwrap();
            let read = scene.world.state.read_view();
            let start = scene
                .world
                .state
                .vehicle_state(scene.cars[0].vehicle)
                .unwrap();
            let traffic = read.binding.revision.traffic();
            let profile = read.binding.profiles.get(start.profile).unwrap();
            let edge = read.compiled_route(start.route).unwrap().edges[0];
            let speed_limit = traffic.lane_speed_limits_millimetres_per_second()[edge.index()];
            let rests = |state: &VehicleState| {
                rests_behind_leader(
                    profile,
                    speed_limit,
                    i64::from(MIN_GAP_MM + slack_mm),
                    state.carry_um,
                    delta_s,
                )
            };
            let position_um = |state: &VehicleState| {
                u64::from(state.progress_mm) * 1_000 + u64::from(state.carry_um)
            };
            for carry_um in [0, 1, 500, 999] {
                let state = VehicleState { carry_um, ..start };
                let next = read
                    .preview_active_vehicle_with_waiting_stop(state, delta_s, None, None)
                    .unwrap()
                    .next
                    .apply(state);
                let starts = next.speed_mm_s > 0 || position_um(&next) > position_um(&state);
                let name = format!("{delta_ms} ms, {slack_mm} mm, {carry_um} um: {next:?}");
                assert_eq!(rests(&state), !starts, "{name}");
                // 停稳之后一直停稳。
                assert!(starts || rests(&next), "{name}");
                beyond_tolerance += usize::from(!starts && slack_mm > 1);
            }
        }
    }
    // 步长较短时，几毫米到几十毫米的余量也不够起步。
    assert!(beyond_tolerance > 0);
}

#[test]
fn a_ring_of_followers_has_no_farthest_position() {
    use super::super::placement_admission_tests::{
        add_edge, install_dt, register_named, revision, spawn,
    };
    let namespace = "runtime/held-ring";
    let revision = revision(namespace, |module| {
        add_edge(module, "a", 30.0, 15.0, Some("b"));
        add_edge(module, "b", 30.0, 15.0, Some("a"));
    });
    let mut world = install_dt(revision, 100);
    let route = register_named(&mut world, namespace, &["a", "b", "a", "b", "a"]);
    let cars: Vec<_> = [
        (0, 10_000),
        (0, 25_000),
        (1, 10_000),
        (1, 25_000),
        (1, 17_000),
    ]
    .into_iter()
    .map(|(edge, front)| spawn(&mut world, route, edge, front, 0).unwrap())
    .collect();
    world.state.ensure_current_occupancy().unwrap();
    for car in cars {
        let state = world.state.vehicle_state(car).unwrap();
        assert_eq!(
            farthest(world.state.read_view(), (&state).into(), 1_000_000),
            None
        );
    }
}

/// 等候车辆与对向左转在同一拍获准时，对向车辆在这一拍的结果。
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Oncoming {
    NotCrossed,
    Crossed,
    Cleared,
}

/// 逐拍推进，核对被挡住的来车始终不超过紧急减速度。返回等候车辆与对向左转同拍获准、
/// 而来车还在驶近时，对向左转在这一拍的结果。
fn follow_the_blocked_approach(scene: &mut Scene, ticks: usize) -> Option<Oncoming> {
    const HEAD: usize = 0;
    const APPROACH: usize = 1;
    const ONCOMING: usize = 2;
    let step_mm_s = EMERGENCY_MM_S2 * scene.world.config().fixed_delta_time_ms() as u32 / 1_000;
    let mut seen = None;
    for _ in 0..ticks {
        let before = scene.speed_mm_s(APPROACH);
        let held = scene.held(APPROACH);
        let ahead = scene.front_mm(ONCOMING) <= STOP_MM;
        scene.step();
        if !scene.completed(APPROACH) {
            let after = scene.speed_mm_s(APPROACH);
            assert!(
                before.saturating_sub(after) <= step_mm_s + 1,
                "{before} -> {after}"
            );
        }
        if seen.is_none()
            && held
            && before > 0
            && ahead
            && scene.granted(HEAD)
            && scene.granted(ONCOMING)
        {
            let front = scene.front_mm(ONCOMING);
            // 冲突段落在停止线后 4 m 到 6 m。
            seen = Some(if front <= STOP_MM {
                Oncoming::NotCrossed
            } else if front < STOP_MM + 6_000 + CAR_MM {
                Oncoming::Crossed
            } else {
                Oncoming::Cleared
            });
        }
    }
    seen
}

#[test]
fn a_blocked_approach_never_brakes_harder_than_emergency_when_both_sides_are_granted() {
    let mut seen = std::collections::BTreeSet::new();
    for delta_ms in [4, 100, 1_000] {
        for (front, speed) in [
            (20_000, 8_000),
            (30_000, 8_000),
            (40_000, 6_000),
            (45_000, 3_000),
        ] {
            let mut scene = Scene::new(
                Layout::AtStop,
                delta_ms,
                &[
                    ("s-left", STOP_MM, 0),
                    ("s-thru", front, speed),
                    ("n-left", STOP_MM, 0),
                    ("n-thru", behind(STOP_MM), 0),
                ],
            );
            seen.extend(follow_the_blocked_approach(
                &mut scene,
                (20_000 / delta_ms) as usize,
            ));
        }
    }
    // 对向左转随直行车驶来，恰在等候车辆获准的那一拍全速越过 Gate。
    for lead in (40_000..59_000).step_by(1_000) {
        for spacing in (24_000..36_000).step_by(1_000) {
            for (front, speed) in [(5_000, 8_000), (20_000, 5_000)] {
                let mut scene = Scene::new(
                    Layout::AtStop,
                    1_000,
                    &[
                        ("s-left", STOP_MM, 0),
                        ("s-thru", front, speed),
                        ("n-left", lead - spacing, 13_000),
                        ("n-thru", lead, 13_000),
                    ],
                );
                seen.extend(follow_the_blocked_approach(&mut scene, 20));
            }
        }
    }
    assert_eq!(
        seen.into_iter().collect::<Vec<_>>(),
        [Oncoming::NotCrossed, Oncoming::Crossed, Oncoming::Cleared]
    );
}

#[test]
fn workers_and_restore_do_not_change_the_result() {
    let side = |left: &'static str, through: &'static str| {
        [
            (left, STOP_MM, 0),
            (through, 45_000, 5_000),
            (left, 35_000, 5_000),
            (through, 25_000, 5_000),
        ]
    };
    let cars: Vec<Car> = side("s-left", "s-thru")
        .into_iter()
        .chain(side("n-left", "n-thru"))
        .collect();
    let mut serial = Scene::new(Layout::AtStop, 100, &cars);
    let mut pooled = Scene::with_workers(Layout::AtStop, 100, 4, &cars);
    let mut restored: Option<Scene> = None;
    let mut held = 0;
    for tick in 0..400 {
        serial.step();
        pooled.step();
        assert_eq!(serial.digest(), pooled.digest(), "{tick}");
        let blocked: Vec<_> = (0..cars.len()).map(|car| serial.held(car)).collect();
        held += usize::from(blocked.contains(&true));
        if let Some(restored) = restored.as_mut() {
            restored.step();
            assert_eq!(serial.digest(), restored.digest(), "{tick}");
        }
        if restored.is_none() && blocked.contains(&true) {
            let bytes = crate::encode_lfrs(&serial.world.capture_snapshot().unwrap());
            let image = crate::restore_lfrs(
                &bytes,
                serial.world.revision(),
                serial.world.profiles().profile_set().clone(),
                serial.world.committed_source().clone(),
                serial.world.config(),
                ExecutionConfig::new(std::num::NonZeroU32::MIN),
                crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
            )
            .unwrap();
            // 恢复后的车辆按生成次序排列，与原来的句柄逐一对应。
            let world = image.into_world();
            let live = world.state.committed.live_order.clone();
            let cars = serial
                .cars
                .iter()
                .zip(live)
                .map(|(car, vehicle)| Placed {
                    vehicle,
                    stations: car.stations.clone(),
                })
                .collect();
            let mut scene = Scene {
                world,
                layout: Layout::AtStop,
                cars,
            };
            let after: Vec<_> = (0..blocked.len()).map(|car| scene.held(car)).collect();
            assert_eq!(blocked, after);
            restored = Some(scene);
        }
    }
    assert!(held > 1 && restored.is_some(), "{held}");
    assert!(serial.all_completed());
}

#[cfg(feature = "placement-fixtures")]
mod admission {
    use super::*;
    use crate::SpawnError;

    /// 按需求值的格点、整份重建后按需求值的格点，以及全量写入后的格点。
    fn cells(scene: &mut Scene) -> [Vec<String>; 3] {
        let world = &mut scene.world;
        let updated = world.contender_cells_for_test();
        world.force_rebuild_contenders_for_test();
        let rebuilt = world.contender_cells_for_test();
        crate::set_full_contender_rebuild(true);
        world.force_rebuild_contenders_for_test();
        let full = world.contender_cells_for_test();
        crate::set_full_contender_rebuild(false);
        world.force_rebuild_contenders_for_test();
        [updated, rebuilt, full]
    }

    #[test]
    fn a_vehicle_inserted_anywhere_in_the_chain_updates_every_follower() {
        let wait = Layout::Deep.wait_mm();
        let oncoming = [("n-left", wait, 0), ("n-thru", 40_000, 5_000)];
        let chains: [&[Car]; 3] = [
            // 中间的左转车接上了等候车辆，后面的直行车不计入。
            &[
                ("s-left", wait, 0),
                ("s-left", 45_000, 3_000),
                ("s-thru", 30_000, 3_000),
                ("s-thru", 15_000, 3_000),
            ],
            // 等候车辆已经让开，后面的直行车照常计入。
            &[
                ("s-left", wait, 0),
                ("s-thru", 35_000, 3_000),
                ("s-thru", 15_000, 3_000),
            ],
            &[
                ("s-left", wait, 0),
                ("s-left", behind(wait), 0),
                ("s-thru", 35_000, 5_000),
                ("s-left", 20_000, 5_000),
            ],
        ];
        // 由不计入变为计入，以及由计入变为不计入。
        let mut changes = [0, 0];
        let mut inserted = 0;
        for chain in chains {
            let cars: Vec<Car> = chain.iter().copied().chain(oncoming).collect();
            for route in ["s-left", "s-thru"] {
                for front in (5_000..STOP_MM).step_by(1_750) {
                    for speed in [0, 3_000] {
                        let mut scene = Scene::new(Layout::Deep, 100, &cars);
                        scene.step();
                        let before: Vec<_> = (0..cars.len()).map(|car| scene.held(car)).collect();
                        // 先建立名单并读一遍全部格点，生成之后留下的旧值才会暴露出来。
                        scene.world.force_rebuild_contenders_for_test();
                        let [updated, rebuilt, full] = cells(&mut scene);
                        assert_eq!(updated, rebuilt);
                        assert_eq!(rebuilt, full);
                        assert_eq!(scene.world.contender_cells_for_test(), full);
                        let (input, _) = scene.input((route, front, speed));
                        if scene.world.spawn_vehicle(input).is_err() {
                            continue;
                        }
                        inserted += 1;
                        let [updated, rebuilt, full] = cells(&mut scene);
                        assert_eq!(updated, rebuilt, "{route} {front} {speed}");
                        assert_eq!(rebuilt, full, "{route} {front} {speed}");
                        for (car, before) in before.into_iter().enumerate() {
                            let after = scene.held(car);
                            changes[0] += usize::from(before && !after);
                            changes[1] += usize::from(!before && after);
                        }
                    }
                }
            }
        }
        assert!(inserted > 50, "{inserted}");
        assert!(changes.iter().all(|count| *count > 0), "{changes:?}");
    }

    /// 后车紧贴着排成长队，最前一辆离等候车辆很远。加入一辆车之后，只要有哪辆车的结论
    /// 变了，准入就必须发现。
    #[test]
    fn a_change_behind_a_tight_queue_is_never_missed() {
        let head = Layout::ShortGap.wait_mm();
        let mut seen = [0, 0];
        for spacing in [CAR_MM, 5_500, CAR_MM + MIN_GAP_MM] {
            let cars: Vec<Car> = [("s-left", head, 0), ("n-thru", 50_000, 13_000)]
                .into_iter()
                .chain([("s-left", STOP_MM, 0)])
                .chain(
                    (0..16)
                        // 第二辆的车尾刚好越过停止线后的冲突区。
                        .map(|at| ("s-left", 64_800 + at * spacing, 0))
                        .filter(|(_, front, _)| front + 2 * CAR_MM <= head),
                )
                .collect();
            let last = cars.last().unwrap().1;
            for front in (last + CAR_MM..=head - CAR_MM).step_by(500) {
                let mut scene = Scene::new(Layout::ShortGap, 4, &cars);
                scene.step();
                let before: Vec<_> = (0..cars.len())
                    .map(|car| scene.held_within_horizon(car))
                    .collect();
                let (input, _) = scene.input(("s-left", front, 0));
                let candidate = {
                    let mut other = Scene::new(Layout::ShortGap, 4, &cars);
                    let (input, _) = other.input(("s-left", front, 0));
                    let vehicle = other
                        .world
                        .state
                        .place_existing_active_vehicle(input)
                        .unwrap();
                    // 准入时新车还没有句柄。
                    VehicleState {
                        handle: super::super::NEW_VEHICLE,
                        ..other.world.state.vehicle_state(vehicle).unwrap()
                    }
                };
                let noticed = scene
                    .world
                    .state
                    .changes_approaches(crate::kernel::phase::NewVehicle {
                        state: &candidate,
                        update_sequence: cars.len() as u32,
                    })
                    .unwrap();
                scene
                    .world
                    .state
                    .place_existing_active_vehicle(input)
                    .unwrap();
                let after: Vec<_> = (0..cars.len())
                    .map(|car| scene.held_within_horizon(car))
                    .collect();
                assert!(noticed || before == after, "{spacing} {front}");
                seen[usize::from(noticed)] += 1;
            }
        }
        assert!(seen.iter().all(|count| *count > 0), "{seen:?}");
    }

    /// 新车车头恰在汇入后路段的起点，后车在另一条汇入边上。
    #[test]
    fn a_vehicle_at_the_start_of_a_merge_updates_followers_on_the_other_branch() {
        // 出口排满，新车停在队尾后面。后车原来到得了清空冲突区的位置，加入之后到不了。
        let mut cars: Vec<Car> = vec![
            ("e-far", STOP_MM - 500, 0),
            ("n-thru", 50_000, 13_000),
            ("e-far", 73_800, 0),
            ("e-far", 69_300, 0),
            ("e-far", 64_800, 0),
        ];
        cars.extend((0..7).map(|at| ("e-far", 120_000 - at * 5_583, 0)));
        let mut scene = Scene::new(Layout::ShortGap, 4, &cars);
        scene.step();
        assert!(!scene.held_within_horizon(0));
        // 先读一遍全部格点，生成之后留下的旧值才会暴露出来。
        scene.world.force_rebuild_contenders_for_test();
        assert!(!scene.world.contender_cells_for_test().is_empty());
        let (input, _) = scene.input(("n-far", STOP_MM, 0));
        let input =
            VehicleSpawnInput::new(input.profile(), input.route(), 3, 0, 0).with_open_entrance();
        let vehicle = scene.world.spawn_vehicle(input).unwrap();
        let state = scene.world.state.vehicle_state(vehicle).unwrap();
        assert_eq!((state.route_edge_index, state.progress_mm), (3, 0));
        assert!(scene.held_within_horizon(0));
        let [updated, rebuilt, full] = cells(&mut scene);
        assert_eq!(updated, rebuilt);
        assert_eq!(rebuilt, full);
    }

    /// 南侧直行正在驶近，北侧左转等它。东侧来车已经停不住，它要用的出口与北侧左转相同。
    fn exit_shared_with_the_yielding_side(approaching: bool, east_mm_s: u32) -> Scene {
        let wait = Layout::Cleared.wait_mm();
        let mut cars = vec![
            ("e-thru", 58_900, east_mm_s),
            ("s-left", wait, 0),
            ("n-left", wait, 0),
            ("n-thru", 30_000, 8_000),
        ];
        if approaching {
            cars.push(("s-thru", 30_000, 6_000));
        }
        let mut scene = Scene::new(Layout::Cleared, 100, &cars);
        scene.step();
        assert!(!scene.granted(2) || !approaching);
        scene
    }

    /// 接在等候车辆后面、还没有对直行让开的左转车。
    const CLOSING: Car = ("s-left", behind(Layout::Cleared.wait_mm()), 0);

    #[test]
    fn a_vehicle_that_releases_the_yielding_side_is_rejected_when_a_third_cannot_stop() {
        let mut scene = exit_shared_with_the_yielding_side(true, 8_000);
        let (input, _) = scene.input(CLOSING);
        let digest = scene.digest();
        assert_eq!(
            scene.world.spawn_vehicle(input),
            Err(SpawnError::StopConstraintUnsatisfiable)
        );
        assert_eq!(scene.digest(), digest);

        // 不检查就放入时，南侧直行不再计入，北侧左转获准并占住出口，东侧来车在一拍内停死。
        let (front, speed) = (scene.front_mm(0), scene.speed_mm_s(0));
        scene
            .world
            .state
            .place_existing_active_vehicle(input)
            .unwrap();
        assert!(scene.held(4));
        scene.step();
        assert!(scene.granted(2) && !scene.granted(0));
        // 以紧急减速度制动时，这一拍至少要走这么远。
        let least = (speed - EMERGENCY_MM_S2 / 20) / 10;
        assert!(scene.front_mm(0) - front < least - 1);
    }

    #[test]
    fn the_same_vehicle_is_admitted_when_no_third_vehicle_is_forced_to_stop() {
        // 东侧来车慢得来得及停下。
        let mut scene = exit_shared_with_the_yielding_side(true, 1_000);
        let (input, _) = scene.input(CLOSING);
        scene.world.spawn_vehicle(input).unwrap();
        assert!(scene.held(4));
    }
}

#[path = "cross_edge_gap.rs"]
mod cross_edge_gap;

#[path = "clearance_windows.rs"]
mod clearance_windows;

#[path = "borrowed_driving.rs"]
mod borrowed_driving;

#[path = "diverging.rs"]
mod diverging;
