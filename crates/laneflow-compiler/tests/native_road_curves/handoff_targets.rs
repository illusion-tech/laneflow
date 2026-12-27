//! #1637 从一条边枚举可登记的横向交接。
use super::*;
use laneflow_compiler::derive_canonical_stable_id_v1;
use laneflow_static_contract::{
    AccessEffect, EntityKind, LaneEdgeId, LaneEdgeOrdinal, ParticipantClassId,
    ParticipantClassOrdinal, RoadCorridorOrdinal,
};
use laneflow_static_network::vehicle::{
    Failure, HandoffSourceEvidence, HandoffSourceModule, HandoffTarget, HandoffTargetSide,
    HandoffTargetsError, HandoffWindow,
};
use laneflow_static_network::{BoundaryOwner, CorridorElement};
use std::collections::BTreeSet;
use std::ops::Bound::{self, Excluded, Included};

type D = RoadEditingDeclaration;
const F: RoadEditingLaneDirection = RoadEditingLaneDirection::Forward;
const B: RoadEditingLaneDirection = RoadEditingLaneDirection::Backward;
const END: BoundaryStation = BoundaryStation::CorridorEndpoint;

struct Lane {
    key: &'static str,
    direction: RoadEditingLaneDirection,
    cuts: &'static [f64],
    next: Option<&'static str>,
}

const fn lane(key: &'static str, direction: RoadEditingLaneDirection) -> Lane {
    Lane {
        key,
        direction,
        cuts: &[],
        next: None,
    }
}

enum Element {
    Section(&'static str, Vec<Lane>),
    Band(&'static str),
}

struct Rule {
    members: [&'static str; 2],
    key: &'static str,
    stations: [BoundaryStation; 2],
    directions: u8,
    effect: u8,
}

const fn rule(
    members: [&'static str; 2],
    key: &'static str,
    stations: [BoundaryStation; 2],
    directions: u8,
    effect: u8,
) -> Rule {
    Rule {
        members,
        key,
        stations,
        directions,
        effect,
    }
}

struct Corridor {
    key: &'static str,
    alignment: &'static str,
    stations: [f64; 2],
    elements: Vec<Element>,
    lane_rules: Vec<(&'static str, Rule)>,
    seam_rules: Vec<Rule>,
    coverage: CrossSectionCoverage,
}

fn corridor(key: &'static str, alignment: &'static str, elements: Vec<Element>) -> Corridor {
    Corridor {
        key,
        alignment,
        stations: [0., f64::INFINITY],
        elements,
        lane_rules: vec![],
        seam_rules: vec![],
        coverage: CrossSectionCoverage::Complete,
    }
}

fn extent(rule: &Rule, members: [BoundaryMemberInput; 2]) -> BoundaryExtentInput {
    let [left, right] = members;
    BoundaryExtentInput {
        left,
        right,
        kind: BoundaryExtentKind::Rule,
        local_key: rule.key.into(),
        low: rule.stations[0],
        high: rule.stations[1],
        payload: Some(BoundaryPayloadInput::CrossingRule {
            directions: rule.directions,
            effect: rule.effect,
        }),
        canvas_selection: None,
    }
}

const ALIGNMENTS: [(&str, f64); 10] = [
    ("multi", 0.),
    ("reverse", 20.),
    ("seam", 40.),
    ("band", 60.),
    ("bare", 80.),
    ("back", 100.),
    ("split", 120.),
    ("closed", 140.),
    ("joined", 160.),
    ("chained", 180.),
];

fn corridors() -> Vec<Corridor> {
    use Element::{Band, Section};
    let mut multi = corridor(
        "multi",
        "multi",
        vec![Section(
            "s",
            vec![
                lane("a", F),
                Lane {
                    cuts: &[20., 40.],
                    ..lane("b", F)
                },
                lane("c", F),
            ],
        )],
    );
    multi.lane_rules = vec![
        ("s", rule(["a", "b"], "ab", [END, END], 3, 1)),
        (
            "s",
            rule(["b", "c"], "low", [END, BoundaryStation::Fixed(30.)], 3, 1),
        ),
        (
            "s",
            rule(["b", "c"], "high", [BoundaryStation::Fixed(30.), END], 3, 1),
        ),
        (
            "s",
            rule(
                ["b", "c"],
                "stop",
                [BoundaryStation::Fixed(10.), BoundaryStation::Fixed(15.)],
                1,
                2,
            ),
        ),
    ];
    // 反向车道须置于独立区段；接缝允许跨越，仍因行驶方向相反不配对。
    let mut reverse = corridor(
        "reverse",
        "reverse",
        vec![
            Section("forward", vec![lane("f", F)]),
            Section("backward", vec![lane("r", B)]),
        ],
    );
    reverse.seam_rules = vec![rule(["forward", "backward"], "fr", [END, END], 3, 1)];
    let mut seam = corridor(
        "seam",
        "seam",
        vec![
            Section("s1", vec![lane("x", F), lane("y", F)]),
            Section("s2", vec![lane("z", F)]),
        ],
    );
    seam.lane_rules = vec![("s1", rule(["x", "y"], "xy", [END, END], 3, 1))];
    seam.seam_rules = vec![rule(["s1", "s2"], "seam", [END, END], 3, 1)];
    let band = corridor(
        "band",
        "band",
        vec![
            Section("s1", vec![lane("p", F)]),
            Band("median"),
            Section("s2", vec![lane("q", F)]),
        ],
    );
    let bare = corridor(
        "bare",
        "bare",
        vec![Section("s", vec![lane("u", F), lane("v", F)])],
    );
    let mut back = corridor(
        "back",
        "back",
        vec![
            Section(
                "s",
                vec![
                    Lane {
                        cuts: &[30.],
                        ..lane("m", B)
                    },
                    lane("n", B),
                ],
            ),
            Section("reference", vec![lane("w", F)]),
        ],
    );
    back.lane_rules = vec![("s", rule(["m", "n"], "mn", [END, END], 3, 1))];
    let split = |key, stations, lanes| Corridor {
        stations,
        ..corridor(key, "split", vec![Section("s", lanes)])
    };
    let pre = split(
        "pre",
        [0., 20.],
        vec![Lane {
            next: Some("mid-a"),
            ..lane("pre-a", F)
        }],
    );
    let mut mid = split(
        "mid",
        [20., 40.],
        vec![
            Lane {
                next: Some("post-a"),
                ..lane("mid-a", F)
            },
            lane("mid-b", F),
        ],
    );
    mid.lane_rules = vec![("s", rule(["mid-a", "mid-b"], "mid", [END, END], 3, 1))];
    let post = split("post", [40., f64::INFINITY], vec![lane("post-a", F)]);
    // 没有完整横断面声明，站位映射不开放动态横移。
    let closed = Corridor {
        coverage: CrossSectionCoverage::None,
        ..corridor(
            "closed",
            "closed",
            vec![Section("s", vec![lane("g", F), lane("h", F)])],
        )
    };
    // 两条允许行在 10 米共用锚点，第三条终点更远一毫米；局部键使它排在最前。
    let fixed = BoundaryStation::Fixed;
    let mut joined = corridor(
        "joined",
        "joined",
        vec![Section("s", vec![lane("ja", F), lane("jb", F)])],
    );
    joined.lane_rules = vec![
        ("s", rule(["ja", "jb"], "b", [fixed(0.), fixed(10.)], 3, 1)),
        ("s", rule(["ja", "jb"], "c", [fixed(10.), fixed(20.)], 3, 1)),
        (
            "s",
            rule(["ja", "jb"], "a", [fixed(0.), fixed(10.001)], 3, 1),
        ),
    ];
    // 200 条首尾相接的允许行，局部键顺序与站位相反。
    let mut chained = corridor(
        "chained",
        "chained",
        vec![Section("s", vec![lane("ca", F), lane("cb", F)])],
    );
    chained.lane_rules = (0..200u16)
        .map(|i| {
            let key: &'static str = Box::leak(format!("r{:03}", 199 - i).into_boxed_str());
            let station = |k: u16| fixed(f64::from(k) * 0.3);
            (
                "s",
                rule(["ca", "cb"], key, [station(i), station(i + 1)], 3, 1),
            )
        })
        .collect();
    vec![
        multi, reverse, seam, band, bare, back, pre, mid, post, closed, joined, chained,
    ]
}

/// 被 `bus` 禁行的边：一条作为目标边、一条作为源边。
const BUS_DENIED: [&str; 2] = ["b-1", "u"];

fn source() -> OwnedRoadEditingSourceBuffer {
    source_with(&|_| true)
}

fn source_with(keep: &dyn Fn(&str) -> bool) -> OwnedRoadEditingSourceBuffer {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let header = RoadEditingModuleHeader::try_new(
        laneflow_compiler::road_editing::NetworkVehicleDesign::PASSENGER,
        "city",
        "native",
        vec![],
        RoadEditingProvenance::direct("handoff targets").unwrap(),
    )
    .unwrap();
    let mut module = RoadEditingSourceModuleBuilder::new(
        header,
        GeometryAccuracyProfile::Fine2Cm,
        GeometryDirectionProfile::Smooth1Deg,
        &limits,
    )
    .unwrap();
    let mut add = |d| {
        module.add_declaration(d).unwrap();
    };
    add(D::CanonicalFrame(
        CanonicalFrameInput::try_new("frame").unwrap(),
    ));
    for class in ["car", "bus"] {
        add(D::ParticipantClass(
            ParticipantClassInput::try_new(class).unwrap(),
        ));
    }
    for (edge, owner) in BUS_DENIED.into_iter().zip(["multi", "bare"]) {
        if !keep(owner) {
            continue;
        }
        add(D::AccessRule(
            AccessRuleInput::try_new(
                format!("deny-{edge}"),
                RoadEditingAccessTarget::LaneEdge(LaneEdgeReference::local(edge).unwrap()),
                AccessEffect::Deny,
                vec![ParticipantClassReference::local("bus").unwrap()],
                0,
            )
            .unwrap(),
        ));
    }
    for c in corridors().into_iter().filter(|c| keep(c.key)) {
        let corridor = RoadCorridorReference::local(c.key).unwrap();
        let section =
            |key: &str| RoadSectionReference::owner_scoped(vec![c.key.into()], key).unwrap();
        let section_of = |lane: &str| {
            c.elements.iter().find_map(|e| match e {
                Element::Section(s, lanes) if lanes.iter().any(|l| l.key == lane) => Some(*s),
                _ => None,
            })
        };
        let lane_ref = |lane: &str| {
            AuthoringLaneReference::owner_scoped(
                vec![c.key.into(), section_of(lane).unwrap().into()],
                lane,
            )
            .unwrap()
        };
        let (reference_section, reference_lane) = c
            .elements
            .iter()
            .find_map(|e| match e {
                Element::Section(s, lanes) => lanes
                    .iter()
                    .find(|l| l.direction == F)
                    .map(|l| (section(s), lane_ref(l.key))),
                Element::Band(_) => None,
            })
            .unwrap();
        let elements = c
            .elements
            .iter()
            .map(|e| match e {
                Element::Section(s, _) => RoadEditingCorridorElement::RoadSection(section(s)),
                Element::Band(b) => RoadEditingCorridorElement::FacilityBand(
                    FacilityBandReference::owner_scoped(vec![c.key.into()], *b).unwrap(),
                ),
            })
            .collect();
        let end = if c.stations[1].is_finite() {
            RoadEditingStationEnd::Finite(c.stations[1])
        } else {
            RoadEditingStationEnd::AlignmentEnd
        };
        let seam_rules = c
            .seam_rules
            .iter()
            .map(|r| {
                extent(
                    r,
                    r.members
                        .map(|s| BoundaryMemberInput::RoadSection(section(s))),
                )
            })
            .collect();
        add(D::RoadCorridor(
            RoadCorridorInput::try_new(
                c.key,
                RoadAlignmentReference::try_new(c.alignment).unwrap(),
                c.stations[0],
                end,
                reference_section,
                reference_lane,
                elements,
            )
            .unwrap()
            .with_cross_section(c.coverage, seam_rules)
            .with_lane_gaps(if c.key == "seam" {
                vec![LaneGapInput {
                    left: BoundaryMemberInput::RoadSection(section("s1")),
                    right: BoundaryMemberInput::RoadSection(section("s2")),
                    width: LinearWidthProfile::try_new(0.101, 0.101).unwrap(),
                    support: vec![GapSupportInput {
                        local_key: "paved".into(),
                        low: END,
                        high: END,
                    }],
                }]
            } else {
                vec![]
            }),
        ));
        for element in &c.elements {
            let (key, lanes) = match element {
                Element::Band(b) => {
                    add(D::FacilityBand(
                        FacilityBandInput::try_new(
                            *b,
                            "median",
                            LinearWidthProfile::try_new(1., 1.).unwrap(),
                            corridor.clone(),
                        )
                        .unwrap(),
                    ));
                    continue;
                }
                Element::Section(key, lanes) => (*key, lanes),
            };
            let rules = c
                .lane_rules
                .iter()
                .filter(|(s, _)| *s == key)
                .map(|(_, r)| {
                    extent(
                        r,
                        r.members
                            .map(|l| BoundaryMemberInput::AuthoringLane(lane_ref(l))),
                    )
                })
                .collect();
            add(D::RoadSection(
                RoadSectionInput::try_new(
                    key,
                    "motorLane",
                    lanes.iter().map(|l| lane_ref(l.key)).collect(),
                    corridor.clone(),
                )
                .unwrap()
                .with_boundary_extents(rules),
            ));
            for l in lanes {
                let keys: Vec<String> = std::iter::once(l.key.to_string())
                    .chain((1..=l.cuts.len()).map(|part| format!("{}-{part}", l.key)))
                    .collect();
                let edges: Vec<_> = keys
                    .iter()
                    .map(|k| LaneEdgeReference::local(k).unwrap())
                    .collect();
                for (index, key) in keys.iter().enumerate() {
                    let next = edges
                        .get(index + 1)
                        .cloned()
                        .or_else(|| l.next.map(|n| LaneEdgeReference::local(n).unwrap()))
                        .into_iter()
                        .collect();
                    add(D::LaneEdge(
                        LaneEdgeInput::try_new(key.clone(), 10.0, next, None).unwrap(),
                    ));
                }
                add(D::AuthoringLane(
                    AuthoringLaneInput::try_new(
                        l.key,
                        edges[0].clone(),
                        l.direction,
                        LinearWidthProfile::try_new(3.5, 3.5).unwrap(),
                        None,
                        section(key),
                    )
                    .unwrap()
                    .with_edge_chain(edges, l.cuts.to_vec())
                    .unwrap()
                    .with_wheel_support(
                        (c.coverage == CrossSectionCoverage::Complete).then_some(true),
                    ),
                ));
            }
        }
    }
    let used: Vec<_> = corridors()
        .into_iter()
        .filter(|c| keep(c.key))
        .map(|c| c.alignment)
        .collect();
    for (key, x) in ALIGNMENTS.into_iter().filter(|(k, _)| used.contains(k)) {
        module
            .add_alignment(
                RoadAlignmentInput::try_new(
                    key,
                    CanonicalFrameReference::local("frame").unwrap(),
                    Program::try_new(p(x, 0., 0.), vec![Segment::line(p(x, 0., 60.))]).unwrap(),
                )
                .unwrap(),
            )
            .unwrap();
    }
    RoadEditingSourceWriter::new(&limits)
        .write(module.finish().unwrap())
        .unwrap()
}

struct Fixture {
    source: OwnedRoadEditingSourceBuffer,
    candidate: PortablePublicationCandidate,
    network: std::sync::Arc<SharedNetworkRevision>,
}

impl Fixture {
    fn new() -> Self {
        let source = source();
        let candidate = publish(&compile_saved(&source).unwrap(), "handoff-targets");
        let network = load_network(&candidate, SpatialBuildOption::Omit);
        Self {
            source,
            candidate,
            network,
        }
    }

    fn edge(&self, key: &str) -> LaneEdgeOrdinal {
        let id = derive_canonical_stable_id_v1(EntityKind::LaneEdge, "city", key).unwrap();
        self.network
            .identity()
            .ordinal(LaneEdgeId::from_untyped(id))
            .unwrap()
    }

    fn class(&self, key: &str) -> ParticipantClassOrdinal {
        let id = derive_canonical_stable_id_v1(EntityKind::ParticipantClass, "city", key).unwrap();
        self.network
            .identity()
            .ordinal(ParticipantClassId::from_untyped(id))
            .unwrap()
    }

    fn name(&self, edge: LaneEdgeOrdinal) -> String {
        let id = self.network.identity().stable_id(edge).unwrap();
        corridors()
            .iter()
            .flat_map(|c| {
                c.elements.iter().flat_map(|e| match e {
                    Element::Section(_, lanes) => lanes
                        .iter()
                        .flat_map(|l| {
                            std::iter::once(l.key.to_string())
                                .chain((1..=l.cuts.len()).map(|n| format!("{}-{n}", l.key)))
                        })
                        .collect::<Vec<_>>(),
                    Element::Band(_) => vec![],
                })
            })
            .find(|k| {
                derive_canonical_stable_id_v1(EntityKind::LaneEdge, "city", k).unwrap()
                    == id.into_untyped()
            })
            .unwrap_or_else(|| format!("#{}", edge.index()))
    }

    /// 以名称、侧别、共同站位与允许子区间描述一组交接目标。
    fn describe(&self, from: &str, class: Option<&str>) -> Vec<Described> {
        self.network
            .handoff_targets(self.edge(from), class.map(|c| self.class(c)))
            .unwrap()
            .map(|t| Described {
                target: self.name(t.edges()[1]),
                side: t.side(),
                common: t.common_stations_mm(),
                allowed: t.allowed_stations_mm().collect(),
            })
            .collect()
    }
}

#[derive(Debug, PartialEq)]
struct Described {
    target: String,
    side: HandoffTargetSide,
    common: [Bound<u64>; 2],
    allowed: Vec<[u64; 2]>,
}

fn d(
    target: &str,
    side: HandoffTargetSide,
    common: [Bound<u64>; 2],
    allowed: &[[u64; 2]],
) -> Described {
    Described {
        target: target.into(),
        side,
        common,
        allowed: allowed.to_vec(),
    }
}

/// 本修订内所有结构边界：区段内相邻车道与走廊相邻元素。
fn owners(network: &SharedNetworkRevision) -> Vec<(BoundaryOwner, u32)> {
    let r = network.traffic().relations();
    let mut out = Vec::new();
    for c in (0..).map(RoadCorridorOrdinal::from_raw) {
        let Some(elements) = r.corridor_elements(c) else {
            break;
        };
        for i in 1..elements.len() {
            out.push((BoundaryOwner::Corridor(c), i as u32 - 1));
        }
        for e in elements {
            if let CorridorElement::RoadSection(s) = *e {
                for i in 1..r.section_lanes(s).unwrap().len() {
                    out.push((BoundaryOwner::Section(s), i as u32 - 1));
                }
            }
        }
    }
    out
}

#[test]
fn handoff_targets_enumerate_neighbours_sides_cuts_and_static_crossing_rules() {
    use HandoffTargetSide::{Left, Right};
    let f = Fixture::new();
    // 同一区段左右两侧；目标车道中途切边时逐边返回，切点归下游边。
    let a_to_b = |allowed: [&[[u64; 2]]; 3]| {
        vec![
            d("b", Right, [Included(0), Excluded(20_000)], allowed[0]),
            d(
                "b-1",
                Right,
                [Included(20_000), Excluded(40_000)],
                allowed[1],
            ),
            d(
                "b-2",
                Right,
                [Included(40_000), Included(60_000)],
                allowed[2],
            ),
        ]
    };
    // 本路网的规则锚点两端各有 1 毫米误差：允许行向内收，低端许可判定的外向舍入
    // 再排除 1 毫米，高端的半开上界 59,999 毫米本身不允许。行驶下游开端点由绑定排除。
    let full = [40_000, 59_998];
    assert_eq!(
        f.describe("a", None),
        a_to_b([&[[2, 20_000]], &[[20_000, 40_000]], &[full]])
    );
    // 禁止行按两端误差外扩到 [9,999, 15,001) 毫米；两条允许行在 30 米共用锚点相接。
    assert_eq!(
        f.describe("b", None),
        [
            d("a", Left, [Included(0), Excluded(20_000)], &[[2, 20_000]]),
            d(
                "c",
                Right,
                [Included(0), Excluded(20_000)],
                &[[2, 9_998], [15_002, 20_000]]
            ),
        ]
    );
    assert_eq!(
        f.describe("b-1", None)[1],
        d(
            "c",
            Right,
            [Included(20_000), Excluded(40_000)],
            &[[20_000, 40_000]]
        )
    );
    // 禁止规则只约束向右；c 向左跨越不受影响。
    let c_rows = f.describe("c", None);
    assert!(c_rows.iter().all(|r| r.side == Left));
    assert_eq!(
        c_rows.iter().map(|r| r.allowed.clone()).collect::<Vec<_>>(),
        [vec![[2, 20_000]], vec![[20_000, 40_000]], vec![full]]
    );
    // 反向车道、隔设施带的区段都不配对。
    for edge in ["f", "r", "p", "q"] {
        assert_eq!(f.describe(edge, None), [], "{edge}");
    }
    // 跨相邻区段接缝：所有者为走廊，左成员是左区段。
    let seam = f.network.handoff_targets(f.edge("y"), None).unwrap();
    let owners: Vec<_> = seam
        .map(|t| (f.name(t.edges()[1]), t.owner(), t.left_index()))
        .collect();
    assert_eq!(owners.len(), 2);
    assert!(matches!(owners[0], (ref x, BoundaryOwner::Section(_), 0) if x == "x"));
    assert!(matches!(owners[1], (ref z, BoundaryOwner::Corridor(_), 0) if z == "z"));
    assert_eq!(
        f.describe("z", None),
        [d(
            "y",
            Left,
            [Included(0), Included(60_000)],
            &[[2, 59_998]]
        )]
    );
    // 没有任何允许规则的边界仍返回相邻目标，允许子区间为空。
    assert_eq!(
        f.describe("u", None),
        [d("v", Right, [Included(0), Included(60_000)], &[])]
    );
    // 逆参考方向行驶：参考方向左侧成员在行驶方向右侧，开端点落在低端。
    assert_eq!(
        f.describe("n", None),
        [
            d(
                "m",
                Right,
                [Excluded(30_000), Included(60_000)],
                &[[30_000, 59_998]]
            ),
            d(
                "m-1",
                Right,
                [Included(0), Included(30_000)],
                &[[2, 30_000]]
            ),
        ]
    );
    assert_eq!(
        f.describe("m", None),
        [d(
            "n",
            Left,
            [Excluded(30_000), Included(60_000)],
            &[[30_000, 59_998]]
        )]
    );
    // 车道中途出现或结束时，只有并存走廊中的边有交接目标。
    assert_eq!(f.describe("pre-a", None), []);
    assert_eq!(f.describe("post-a", None), []);
    assert_eq!(
        f.describe("mid-a", None),
        [d(
            "mid-b",
            Right,
            [Included(0), Included(20_000)],
            &[[2, 19_998]]
        )]
    );
}

#[test]
fn handoff_targets_filter_classes_and_report_input_errors() {
    let f = Fixture::new();
    let names = |from: &str, class| -> Vec<String> {
        f.describe(from, class)
            .into_iter()
            .map(|r| r.target)
            .collect()
    };
    assert_eq!(names("a", None), ["b", "b-1", "b-2"]);
    assert_eq!(names("a", Some("car")), ["b", "b-1", "b-2"]);
    assert_eq!(names("a", Some("bus")), ["b", "b-2"]);
    // 允许子区间不随车型变化。
    assert_eq!(f.describe("a", Some("bus"))[1], f.describe("a", None)[2]);
    let n = &f.network;
    let bus = Some(f.class("bus"));
    assert_eq!(
        n.handoff_targets(f.edge("u"), bus).err(),
        Some(HandoffTargetsError::SourceDenied)
    );
    let edges = n.traffic().lane_edge_count();
    assert_eq!(
        n.handoff_targets(LaneEdgeOrdinal::from_raw(edges), None)
            .err(),
        Some(HandoffTargetsError::InvalidEdge)
    );
    assert_eq!(
        n.handoff_targets(f.edge("a"), Some(ParticipantClassOrdinal::from_raw(99)))
            .err(),
        Some(HandoffTargetsError::InvalidClass)
    );
    assert_eq!(
        n.handoff_targets(f.edge("g"), None).err(),
        Some(HandoffTargetsError::Unavailable)
    );
}

#[test]
fn handoff_targets_agree_with_pairwise_binding_and_every_allowed_window_registers() {
    let f = Fixture::new();
    let n = &f.network;
    let revision = n.network_revision();
    let checked = super::handoff_binding::checked_bundle(&f.candidate);
    let modules = [HandoffSourceModule {
        namespace: "city",
        document_key: "native",
        source_bytes: f.source.as_bytes(),
    }];
    let evidence = HandoffSourceEvidence::check(n, &checked, &modules).unwrap();
    let r = n.traffic().relations();
    let owners = owners(n);
    let edges: Vec<_> = (0..n.traffic().lane_edge_count())
        .map(LaneEdgeOrdinal::from_raw)
        .collect();
    let mut windows = 0;
    for &from in &edges {
        let targets: Vec<HandoffTarget<'_>> = match n.handoff_targets(from, None) {
            Ok(targets) => targets.collect(),
            Err(HandoffTargetsError::Unavailable) => {
                // 走廊未开放时绑定同样不可用。
                assert!(owners.iter().all(|&(owner, left_index)| {
                    edges.iter().all(|&to| {
                        n.bind_handoff_window(
                            revision,
                            HandoffWindow {
                                edges: [from, to],
                                owner,
                                left_index,
                                stations_mm: [0, 0],
                            },
                        )
                        .is_err()
                    })
                }));
                continue;
            }
            Err(e) => panic!("{e:?}"),
        };
        let found: BTreeSet<_> = targets
            .iter()
            .map(|t| (t.edges()[1], t.owner(), t.left_index()))
            .collect();
        assert_eq!(found.len(), targets.len());
        let length = r
            .lane_edge_authoring_lane(from)
            .and_then(|l| r.section_corridor(r.authoring_section(l)?))
            .and_then(|c| n.station_mapping().corridor_domain(c))
            .map(|d| d.length_mm());
        let mut expected = BTreeSet::new();
        if let Some(length) = length {
            for &to in &edges {
                for &(owner, left_index) in &owners {
                    let window = HandoffWindow {
                        edges: [from, to],
                        owner,
                        left_index,
                        stations_mm: [0, length],
                    };
                    if n.bind_handoff_window(revision, window).is_ok() {
                        expected.insert((to, owner, left_index));
                    }
                }
            }
        }
        assert_eq!(found, expected, "{}", f.name(from));
        // 先左后右。
        assert!(!targets.windows(2).any(|w| {
            w[0].side() == HandoffTargetSide::Right && w[1].side() == HandoffTargetSide::Left
        }));
        for t in &targets {
            let [lo, hi] = t.common_stations_mm();
            let common = n
                .bind_handoff_window(revision, t.window([0, length.unwrap()]))
                .unwrap()
                .common_stations_mm();
            assert_eq!([lo, hi], common);
            let allowed: Vec<_> = t.allowed_stations_mm().collect();
            assert!(allowed.windows(2).all(|w| w[0][1] < w[1][0]));
            for stations in allowed {
                windows += 1;
                let window = t.window(stations);
                let binding = n.bind_handoff_window(revision, window).unwrap();
                // 跨修订重绑与登记时检查同一组静态许可。
                assert_eq!(
                    n.rebind_handoff_window(n, binding, &evidence, &evidence),
                    Ok(binding),
                    "{} -> {} {stations:?}",
                    f.name(from),
                    f.name(t.edges()[1])
                );
            }
        }
    }
    assert!(windows > 20);
}

#[test]
fn allowed_upper_bound_stops_before_the_first_denied_millimetre() {
    let f = Fixture::new();
    let n = &f.network;
    let revision = n.network_revision();
    let checked = super::handoff_binding::checked_bundle(&f.candidate);
    let modules = [HandoffSourceModule {
        namespace: "city",
        document_key: "native",
        source_bytes: f.source.as_bytes(),
    }];
    let evidence = HandoffSourceEvidence::check(n, &checked, &modules).unwrap();
    for (from, to) in [("b", "c"), ("a", "b-2"), ("n", "m"), ("mid-a", "mid-b")] {
        let target = n
            .handoff_targets(f.edge(from), None)
            .unwrap()
            .find(|t| t.edges()[1] == f.edge(to))
            .unwrap();
        for [lo, hi] in target.allowed_stations_mm() {
            let [_, common_hi] = target.common_stations_mm();
            let last = match common_hi {
                Included(v) | Excluded(v) => v,
                Bound::Unbounded => unreachable!(),
            };
            if hi < last {
                let wider = target.window([lo, hi + 1]);
                let binding = n.bind_handoff_window(revision, wider).unwrap();
                assert_eq!(
                    n.rebind_handoff_window(n, binding, &evidence, &evidence),
                    Err(Failure::Binding),
                    "{from} -> {to} [{lo}, {}]",
                    hi + 1
                );
            }
        }
    }
}

#[test]
fn allowed_stations_cover_windows_that_rebind_accepts_regardless_of_rule_layout() {
    let f = Fixture::new();
    let n = &f.network;
    let revision = n.network_revision();
    let checked = super::handoff_binding::checked_bundle(&f.candidate);
    let modules = [HandoffSourceModule {
        namespace: "city",
        document_key: "native",
        source_bytes: f.source.as_bytes(),
    }];
    let evidence = HandoffSourceEvidence::check(n, &checked, &modules).unwrap();
    // 共用锚点的允许行不因冗余规则或键序被切断；规则很多时正常长度的窗口不因预算缺失。
    for (from, to, window) in [
        ("ja", "jb", [2_000, 18_000]),
        ("jb", "ja", [2_000, 18_000]),
        ("ca", "cb", [21_000, 51_000]),
        ("cb", "ca", [1_000, 59_000]),
    ] {
        let target = n
            .handoff_targets(f.edge(from), None)
            .unwrap()
            .find(|t| t.edges()[1] == f.edge(to))
            .unwrap();
        let binding = n
            .bind_handoff_window(revision, target.window(window))
            .unwrap();
        assert_eq!(
            n.rebind_handoff_window(n, binding, &evidence, &evidence),
            Ok(binding),
            "{from} {window:?}"
        );
        let allowed: Vec<_> = target.allowed_stations_mm().collect();
        assert!(
            allowed
                .iter()
                .any(|&[lo, hi]| lo <= window[0] && window[1] <= hi),
            "{from}: {allowed:?}"
        );
        assert_eq!(allowed.len(), 1, "{from}: {allowed:?}");
    }
}
