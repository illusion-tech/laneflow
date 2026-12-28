//! quickstart 的路网，启动时现编：两条双向街道在一个信号路口十字相交，路口的东端和北端、
//! 西端和南端各绕过一个街区接在一起，所以车一直有路可走。
//!
//! 真实项目里，这份数据由编译器提前生成，程序只管读取。
use std::{error::Error, iter, sync::Arc};

use bevy_math::Vec2;
use laneflow_compiler::{
    GateInterpretation, GateProhibition, JunctionInput, JunctionReference, LaneEdgeReference,
    ManeuverGateInput, ManeuverGateReference, ManeuverPathInput, ManeuverPathReference,
    MovementInput, MovementReference, OwnerQualifiedReference, PolicyGateRuleInput,
    PolicyInputSource, RegulationIdentity, RightOfWayPolicySetInput, SignalControlInput,
    SignalControllerInput, SignalGroupInput, SignalGroupReference, SignalGroupStateInput,
    SignalPhaseInput, StopLineInput, StopLineReference,
};
use laneflow_runtime::PolicyPin;
use laneflow_static_contract::{
    EntityKind, LaneEdgeOrdinal, RightOfWayPolicySetId, SignalAspect, VehicleProfileOrdinal,
};
use laneflow_static_network::{CheckedParticipantProfileSet, SharedNetworkRevision};

use super::{
    authoring::{self, Draft, LANE_WIDTH, debug},
    bends,
};

const NAMESPACE: &str = "bevy/quickstart";
const POLICY: &str = "signals";
/// 停止线离路口中心多远，两个街区有多大，街区的拐角多圆（米）。
const MOUTH: f32 = 12.0;
const BLOCK: Vec2 = Vec2::new(64.0, 58.0);
const CORNER: f32 = 16.0;
/// 绿灯、黄灯和全红各多久（毫秒），都是一拍 16 毫秒的整数倍。
const GREEN: u64 = 10_000;
const YELLOW: u64 = 3_200;
const ALL_RED: u64 = 2_000;

const GROUPS: [&str; 2] = ["east-west", "north-south"];
/// 穿过路口的一个方向：从哪条街来，到哪条街去，朝哪边，听哪一组信号。
struct Crossing {
    key: &'static str,
    from: &'static str,
    to: &'static str,
    ahead: Vec2,
    group: &'static str,
}

const CROSSINGS: [Crossing; 4] = [
    Crossing {
        key: "eastbound",
        from: "south-west-out",
        to: "north-east-out",
        ahead: Vec2::X,
        group: GROUPS[0],
    },
    Crossing {
        key: "southbound",
        from: "north-east-out",
        to: "south-west-out",
        ahead: Vec2::Y,
        group: GROUPS[1],
    },
    Crossing {
        key: "westbound",
        from: "north-east-back",
        to: "south-west-back",
        ahead: Vec2::NEG_X,
        group: GROUPS[0],
    },
    Crossing {
        key: "northbound",
        from: "south-west-back",
        to: "north-east-back",
        ahead: Vec2::NEG_Y,
        group: GROUPS[1],
    },
];

/// 两条环线，方向相反，各按顺序穿过路口两次。
const LOOPS: [[usize; 2]; 2] = [[0, 1], [3, 2]];

/// 每条街分成前后两条车道：后一条通向停止线。路线不能停在有停止线的车道上，所以终点落在前一条。
fn near(street: &str) -> String {
    format!("{street}-near")
}

fn far(street: &str) -> String {
    format!("{street}-far")
}

/// 编出路网；向东、向西的车先走。
pub fn revision() -> Result<Arc<SharedNetworkRevision>, Box<dyn Error>> {
    let mut draft = Draft::new(NAMESPACE)?;
    let right = LANE_WIDTH * 0.5;
    // 每个街区两条车道，方向相反；`out` 从东西向的街出发，绕到南北向的街。
    for (block, corner) in [
        ("north-east", BLOCK * Vec2::new(1.0, -1.0)),
        ("south-west", BLOCK * Vec2::new(-1.0, 1.0)),
    ] {
        let (east_west, north_south) = (Vec2::new(corner.x, 0.0), Vec2::new(0.0, corner.y));
        let ends = [east_west, north_south].map(|way| way.normalize() * MOUTH);
        let mut street =
            bends::rounded(&[ends[0], east_west, corner, north_south, ends[1]], CORNER);
        // 路口两侧的车道方向相反：东北街区由东头驶出，西南街区由南头驶出。
        if block == "south-west" {
            street.reverse();
        }
        for way in ["out", "back"] {
            let key = format!("{block}-{way}");
            let next = CROSSINGS.iter().find(|crossing| crossing.from == key);
            let next = next.ok_or("车道没有接上路口")?.key;
            let line = bends::aside(&street, right);
            let middle = line.len() / 2;
            draft.lane(&near(&key), &line[..=middle], &[&far(&key)])?;
            draft.lane(&far(&key), &line[middle..], &[next])?;
            street.reverse();
        }
    }
    let module = &mut draft.module;
    module
        .add_junction(JunctionInput {
            junction_key: "junction",
        })
        .map_err(debug)?;
    for group in GROUPS {
        module
            .add_signal_group(SignalGroupInput {
                signal_group_key: group,
            })
            .map_err(debug)?;
    }
    for crossing in CROSSINGS {
        let Crossing {
            key, ahead, group, ..
        } = crossing;
        let (from, to) = (&far(crossing.from), &near(crossing.to));
        let aside = ahead.perp() * right;
        draft.lane(key, &[aside - ahead * MOUTH, aside + ahead * MOUTH], &[to])?;
        draft
            .module
            .add_movement(MovementInput {
                movement_key: key,
                junction: JunctionReference::local("junction"),
                directed_entry_approach_key: from,
                directed_exit_approach_key: to,
                turn_direction: None,
            })
            .map_err(debug)?
            .add_maneuver_path(ManeuverPathInput {
                maneuver_path_key: key,
                movement: MovementReference::local(key),
                entry_edge: LaneEdgeReference::local(from),
                internal_edges: &[LaneEdgeReference::local(key)],
                exit_edge: LaneEdgeReference::local(to),
            })
            .map_err(debug)?
            .add_stop_line(StopLineInput {
                stop_line_key: key,
                lane_edge: LaneEdgeReference::local(from),
            })
            .map_err(debug)?
            .add_maneuver_gate(ManeuverGateInput {
                maneuver_gate_key: key,
                maneuver_path: ManeuverPathReference::local(key),
                transition_index: 0,
                stop_line: StopLineReference::local(key),
                signal_control: SignalControlInput::Group(SignalGroupReference::local(group)),
            })
            .map_err(debug)?;
    }
    signals(&mut draft)?;
    policy_set(&mut draft)?;
    Ok(draft.publish(None)?.revision)
}

/// 两组信号轮流放行，中间有黄灯和全红。
fn signals(draft: &mut Draft) -> Result<(), String> {
    use SignalAspect::{Green, Red, Yellow};
    let groups = GROUPS.map(SignalGroupReference::local);
    let program = [
        ("east-west-green", GREEN, [Green, Red]),
        ("east-west-yellow", YELLOW, [Yellow, Red]),
        ("east-west-clear", ALL_RED, [Red, Red]),
        ("north-south-green", GREEN, [Red, Green]),
        ("north-south-yellow", YELLOW, [Red, Yellow]),
        ("north-south-clear", ALL_RED, [Red, Red]),
    ];
    let states = program.map(|(.., aspects)| {
        [0, 1].map(|index| SignalGroupStateInput {
            signal_group: groups[index],
            aspect: aspects[index],
        })
    });
    let phases: Vec<_> = program
        .iter()
        .zip(&states)
        .map(|((key, duration_ms, _), states)| SignalPhaseInput {
            signal_phase_key: key,
            duration_ms: *duration_ms,
            states,
        })
        .collect();
    draft
        .module
        .add_signal_controller(SignalControllerInput {
            signal_controller_key: "controller",
            offset_ms: 0,
            signal_groups: &groups,
            phases: &phases,
        })
        .map(|_| ())
        .map_err(debug)
}

/// 路权规则：绿灯时直接通行，不必让别的方向。
fn policy_set(draft: &mut Draft) -> Result<(), String> {
    let span = draft.module.policy_source_span();
    let source = PolicyInputSource {
        primary: &span,
        contributing: &[],
    };
    let rules = CROSSINGS.map(|Crossing { key, .. }| PolicyGateRuleInput {
        rule_key: key,
        gate: OwnerQualifiedReference {
            target: ManeuverGateReference::local(key),
            owner_keys: &[],
        },
        participant_classes: None,
        interpretation: GateInterpretation::ProtectedGroup,
        prohibition: GateProhibition::None,
        evidence_keys: &[],
        source,
        protected_phases: None,
        permissive_phases: None,
    });
    draft
        .module
        .add_right_of_way_policy_set(RightOfWayPolicySetInput {
            policy_set_key: POLICY,
            regulation: RegulationIdentity {
                jurisdiction: "example",
                version: "1",
                source: Some("LaneFlow quickstart"),
            },
            evidence: &[],
            gap_profiles: &[],
            stream_rules: &[],
            gate_rules: &rules,
            source,
        })
        .map(|_| ())
        .map_err(debug)
}

/// 路网里可以有几套路权规则，用哪一套由宿主按稳定身份指定。
pub fn policy() -> Result<PolicyPin, String> {
    let id = authoring::stable(EntityKind::RightOfWayPolicySet, NAMESPACE, POLICY)?;
    Ok(PolicyPin {
        policy: RightOfWayPolicySetId::from_untyped(id),
    })
}

/// 两条环线，各绕 `laps` 圈，再穿过一次路口，停在街区里。
pub fn routes(
    revision: &SharedNetworkRevision,
    laps: usize,
) -> Result<[Vec<LaneEdgeOrdinal>; 2], String> {
    let edge = |key: &str| authoring::edge(revision, NAMESPACE, key);
    let [out, back] = LOOPS.map(|crossings| -> Result<Vec<_>, String> {
        let mut lap = Vec::new();
        for Crossing { key, from, .. } in crossings.map(|index| &CROSSINGS[index]) {
            lap.extend([edge(&near(from))?, edge(&far(from))?, edge(key)?]);
        }
        let last = lap[0];
        Ok(iter::repeat_n(lap, laps).flatten().chain([last]).collect())
    });
    Ok([out?, back?])
}

/// 车型单独编成一份配置集，不在路网里；同一份可以配别的路网。
pub fn car() -> Result<(Arc<CheckedParticipantProfileSet>, VehicleProfileOrdinal), Box<dyn Error>> {
    let profiles = authoring::profiles(NAMESPACE)?;
    let car = authoring::car(&profiles, NAMESPACE)?;
    Ok((profiles, car))
}
