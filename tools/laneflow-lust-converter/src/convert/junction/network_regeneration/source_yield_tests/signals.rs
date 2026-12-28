//! 信号路口的合成用例。灯色逐字对应机动，相位依次给出秒数和灯色。

use laneflow_compiler::GateInterpretation::{
    self, PermissiveGroup, PhasedGroup, ProtectedGroup, Uncontrolled,
};
use laneflow_static_contract::{RightOfWayPolicySetOrdinal, SignalGroupOrdinal};

use super::*;

const IDS: [&str; 6] = ["Si", "Wo", "Ni", "So", "Wi", "Eo"];

fn signalled(turns: &[Turn], phases: &[(u32, &str)]) -> SumoNetwork {
    let lanes: Vec<_> = IDS.iter().map(|id| lane(id)).collect();
    signalled_network(&lanes, turns, phases)
}

/// 一道门在制品里的解释，以及它在各相位的有效等级。只列绿灯相位。
#[derive(Debug, PartialEq)]
struct Level {
    transition: u32,
    interpretation: GateInterpretation,
    greens: Vec<(usize, GateInterpretation)>,
}

/// 直接从静态路网读出一条机动的全部门，不经过转换器自己的核对。
fn levels(
    converted: &Converted,
    turns: &[Turn],
    index: usize,
    phases: &[(u32, &str)],
) -> Vec<Level> {
    let turn = &turns[index];
    let route = converted.route(turn.from, turn.to);
    let traffic = converted.revision.traffic();
    let policy = converted
        .revision
        .policy()
        .policy(RightOfWayPolicySetOrdinal::from_raw(0))
        .unwrap();
    let count = traffic.entity_counts().count(EntityKind::ManeuverGate);
    let mut levels: Vec<_> = (0..count)
        .map(ManeuverGateOrdinal::from_raw)
        .filter_map(|ordinal| {
            let gate = traffic.relations().maneuver_gate(ordinal).unwrap();
            let edges = traffic.maneuvers().maneuver_path(gate.path()).unwrap();
            if edges.edges() != route {
                return None;
            }
            let rules = policy.gate_classes(ordinal);
            assert_eq!(
                rules.len(),
                traffic.entity_counts().count(EntityKind::ParticipantClass) as usize
            );
            let rule = rules.first().unwrap();
            for &other in &rules[1..] {
                assert_eq!(other.interpretation(), rule.interpretation());
                for phase in 0..phases.len() {
                    assert_eq!(
                        policy.gate_interpretation_at(other, phase),
                        policy.gate_interpretation_at(*rule, phase)
                    );
                }
            }
            let greens = if gate.signal_group().is_some() {
                (0..phases.len())
                    .filter(|&phase| matches!(phases[phase].1.as_bytes()[index], b'G' | b'g'))
                    .map(|phase| (phase, policy.gate_interpretation_at(*rule, phase).unwrap()))
                    .collect()
            } else {
                Vec::new()
            };
            Some(Level {
                transition: gate.transition_index(),
                interpretation: rule.interpretation(),
                greens,
            })
        })
        .collect();
    levels.sort_by_key(|level| level.transition);
    levels
}

fn entry(interpretation: GateInterpretation, greens: &[(usize, GateInterpretation)]) -> Level {
    Level {
        transition: 0,
        interpretation,
        greens: greens.to_vec(),
    }
}

/// 来源为 `G`、制品里却是许可的相位，须与报告逐条相同；来源为 `g` 的相位不得受保护。
fn assert_report_covers_every_change(
    converted: &Converted,
    turns: &[Turn],
    phases: &[(u32, &str)],
) {
    for (index, turn) in turns.iter().enumerate() {
        let mut changed = Vec::new();
        for (phase, level) in levels(converted, turns, index, phases)
            .into_iter()
            .flat_map(|level| level.greens)
        {
            match (phases[phase].1.as_bytes()[index], level) {
                (b'G', ProtectedGroup) | (b'g', PermissiveGroup) => {}
                (b'G', PermissiveGroup) => changed.push(format!("sumo:J:phase-{phase}")),
                other => panic!("{index}: phase {phase} is {other:?}"),
            }
        }
        let record = converted.record(turn.from, turn.to);
        let reported: Vec<_> = record
            .get("yieldingGreens")
            .and_then(|rows| rows.as_array())
            .into_iter()
            .flatten()
            .map(|row| {
                assert!(!row["yieldTo"].as_array().unwrap().is_empty(), "{record}");
                row["phase"].as_str().unwrap()
            })
            .collect();
        assert_eq!(reported, changed, "{index}");
    }
}

/// 左转让对向直行，横穿的直行让前两者。
const CROSSING: [Turn; 3] = [
    turn("Si", "Wo", &[1]),
    turn("Ni", "So", &[]),
    turn("Wi", "Eo", &[0, 1]),
];

#[test]
fn entry_gates_keep_the_source_level_of_every_green_phase() {
    let phases = [
        (20, "gGr"),
        (3, "gyr"),
        (6, "Grr"),
        (3, "yrr"),
        (20, "rrG"),
        (3, "rry"),
    ];
    let converted = convert(&signalled(&CROSSING, &phases)).unwrap();
    let levels = |index| levels(&converted, &CROSSING, index, &phases);
    assert_eq!(
        levels(0),
        [entry(
            PhasedGroup,
            &[
                (0, PermissiveGroup),
                (1, PermissiveGroup),
                (2, ProtectedGroup)
            ]
        )]
    );
    assert_eq!(levels(1), [entry(ProtectedGroup, &[(0, ProtectedGroup)])]);
    assert_eq!(levels(2), [entry(ProtectedGroup, &[(4, ProtectedGroup)])]);
    assert!(converted.record("Si", "Wo").get("yieldingGreens").is_none());

    // 没有单独的左转相位时全部是许可绿。
    let phases = [(20, "gGr"), (3, "yyr"), (20, "rrG"), (3, "rry")];
    let converted = convert(&signalled(&CROSSING, &phases)).unwrap();
    assert_eq!(
        super::signals::levels(&converted, &CROSSING, 0, &phases),
        [entry(PermissiveGroup, &[(0, PermissiveGroup)])]
    );
}

#[test]
fn signalled_gates_without_any_conflict_still_carry_an_installable_policy() {
    // 两条对向直行互不相交。没有冲突区时，运行时仍要按策略解释这两道门。
    let turns = [turn("Si", "No", &[]), turn("Ni", "So", &[])];
    let lanes: Vec<_> = ["Si", "No", "Ni", "So"].iter().map(|id| lane(id)).collect();
    let phases = [(4, "rG"), (3, "ry"), (20, "Gr"), (3, "yr")];
    // 没有让行，不需要间隙参数。
    let converted = convert_with(&signalled_network(&lanes, &turns, &phases), None).unwrap();
    assert_eq!(converted.zone_count(), 0);
    assert_eq!(
        levels(&converted, &turns, 0, &phases),
        [entry(ProtectedGroup, &[(2, ProtectedGroup)])]
    );
    assert_eq!(
        levels(&converted, &turns, 1, &phases),
        [entry(ProtectedGroup, &[(0, ProtectedGroup)])]
    );
    assert_report_covers_every_change(&converted, &turns, &phases);

    // 安装后按灯色放行：前 7 s 红灯，车辆停在停止线前，转绿后驶出。
    let route = converted.route("Si", "No");
    let seen = drive(
        &converted,
        &[Start {
            route: &route,
            front_mm: STOP_MM - 5_000,
            speed_mm_s: 0,
        }],
        600,
    );
    let crossed = seen.iter().position(|tick| tick[0].front_mm > STOP_MM);
    assert!(
        crossed.is_some_and(|tick| (70..80).contains(&tick)),
        "{crossed:?}"
    );
    assert!(seen.last().unwrap()[0].completed, "{:?}", seen.last());
}

#[test]
fn yields_that_red_always_separates_become_exclusions() {
    let phases = [(20, "gGr"), (3, "yyr"), (20, "rrG"), (3, "rry")];
    let converted = convert(&signalled(&CROSSING, &phases)).unwrap();
    // 同时放行的左转和对向直行仍按来源让行，横穿的直行只保留互斥。
    assert_eq!(
        converted.gates(&CROSSING, 0).zones,
        zones(&[("Ni-So", 0, true), ("Wi-Eo", 0, false)])
    );
    assert_eq!(
        converted.gates(&CROSSING, 2).zones,
        zones(&[("Ni-So", 0, false), ("Si-Wo", 0, false)])
    );
    let mut ordered = [converted.id("Si", "Wo"), converted.id("Ni", "So")];
    ordered.sort_unstable();
    let record = converted.record("Wi", "Eo");
    let mut listed: Vec<_> = record["signalOrderedYields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap())
        .collect();
    listed.sort_unstable();
    assert_eq!(listed, ordered);
    assert!(
        converted
            .record("Si", "Wo")
            .get("signalOrderedYields")
            .is_none()
    );

    // 黄灯时车辆仍可驶入。横穿的直行在对方黄灯时已经放行，先后仍由让行给出。
    let phases = [(20, "gGr"), (3, "yyG"), (20, "rrG"), (3, "rry")];
    let converted = convert(&signalled(&CROSSING, &phases)).unwrap();
    assert_eq!(
        converted.gates(&CROSSING, 2).zones,
        zones(&[("Ni-So", 0, true), ("Si-Wo", 0, true)])
    );
}

#[test]
fn a_protected_green_that_still_yields_at_the_stop_line_becomes_permissive() {
    // 第一个相位左转与它让的直行同为保护绿；第二个相位直行转黄，车辆仍可驶入；第三个相位只有
    // 左转放行。
    let phases = [
        (20, "GGr"),
        (3, "Gyr"),
        (6, "Grr"),
        (3, "yrr"),
        (20, "rrG"),
        (3, "rry"),
    ];
    let converted = convert(&signalled(&CROSSING, &phases)).unwrap();
    assert_eq!(
        levels(&converted, &CROSSING, 0, &phases),
        [entry(
            PhasedGroup,
            &[
                (0, PermissiveGroup),
                (1, PermissiveGroup),
                (2, ProtectedGroup)
            ]
        )]
    );
    assert_eq!(
        levels(&converted, &CROSSING, 1, &phases),
        [entry(ProtectedGroup, &[(0, ProtectedGroup)])]
    );
    let yield_to = [converted.id("Ni", "So")];
    assert_eq!(
        converted.record("Si", "Wo")["yieldingGreens"],
        serde_json::json!([
            {"phase": "sumo:J:phase-0", "yieldTo": yield_to},
            {"phase": "sumo:J:phase-1", "yieldTo": yield_to},
        ])
    );
    assert_report_covers_every_change(&converted, &CROSSING, &phases);

    // 左转的绿灯内直行一直是红灯，但左转转黄时直行已经放行。黄灯沿用前一段绿灯的等级。
    let phases = [
        (6, "Grr"),
        (3, "yGr"),
        (20, "rGr"),
        (3, "ryr"),
        (20, "rrG"),
        (3, "rry"),
    ];
    let converted = convert(&signalled(&CROSSING, &phases)).unwrap();
    assert_eq!(
        levels(&converted, &CROSSING, 0, &phases),
        [entry(PermissiveGroup, &[(0, PermissiveGroup)])]
    );
    assert_report_covers_every_change(&converted, &CROSSING, &phases);

    // 让行对象不受信号控制，随时可能驶入，全部绿灯相位都是许可。
    let phases = [(20, "G.r"), (3, "y.r"), (20, "r.G"), (3, "r.y")];
    let converted = convert(&signalled(&CROSSING, &phases)).unwrap();
    assert_eq!(
        levels(&converted, &CROSSING, 0, &phases),
        [entry(PermissiveGroup, &[(0, PermissiveGroup)])]
    );
    assert_eq!(
        levels(&converted, &CROSSING, 1, &phases),
        [entry(Uncontrolled, &[])]
    );
    assert_report_covers_every_change(&converted, &CROSSING, &phases);
}

#[test]
fn a_target_under_another_controller_may_be_released_in_every_phase() {
    // 对向直行改由控制器 `K` 控制。两份程序的灯色此时互相错开，但控制器之间没有同步关系，不能
    // 据此认为左转放行时它一定是红灯。
    let phases = [
        (6, "Grr"),
        (3, "yrr"),
        (20, "rGr"),
        (3, "ryr"),
        (20, "rrG"),
        (3, "rry"),
    ];
    let mut network = signalled(&CROSSING, &phases);
    let mut other = network.tl_logics[0].clone();
    other.id = "K".to_owned();
    network.tl_logics.push(other);
    let oncoming = network
        .connections
        .iter_mut()
        .find(|link| link.from_edge_id == "Ni")
        .unwrap();
    oncoming.tl_id = Some("K".to_owned());
    let converted = convert(&network).unwrap();
    // 左转和横穿的直行都仍让它，两者之间始终由红灯隔开，只保留互斥。
    assert_eq!(
        converted.gates(&CROSSING, 0).zones,
        zones(&[("Ni-So", 0, true), ("Wi-Eo", 0, false)])
    );
    assert_eq!(
        converted.gates(&CROSSING, 2).zones,
        zones(&[("Ni-So", 0, true), ("Si-Wo", 0, false)])
    );
    assert_eq!(
        levels(&converted, &CROSSING, 0, &phases),
        [entry(PermissiveGroup, &[(0, PermissiveGroup)])]
    );
    assert_eq!(
        levels(&converted, &CROSSING, 1, &phases),
        [entry(ProtectedGroup, &[(2, ProtectedGroup)])]
    );
    assert_eq!(
        levels(&converted, &CROSSING, 2, &phases),
        [entry(PermissiveGroup, &[(4, PermissiveGroup)])]
    );
    let yield_to = [converted.id("Ni", "So")];
    for (from, to, phase) in [("Si", "Wo", 0), ("Wi", "Eo", 4)] {
        assert_eq!(
            converted.record(from, to)["yieldingGreens"],
            serde_json::json!([{
                "phase": format!("sumo:J:phase-{phase}"),
                "yieldTo": yield_to,
            }])
        );
    }
    assert_report_covers_every_change(&converted, &CROSSING, &phases);
}

#[test]
fn a_waiting_maneuver_keeps_yielding_to_the_approach_it_waits_for() {
    // 左转与对向直行始终由红灯隔开，但来源在内部等候点把它列为来车。
    let phases = [
        (6, "Grr"),
        (3, "yrr"),
        (20, "rGr"),
        (3, "ryr"),
        (20, "rrG"),
        (3, "rry"),
    ];
    let converted = convert(&signalled(&WAITING_LEFT, &phases)).unwrap();
    assert_eq!(
        converted.gates(&WAITING_LEFT, 0).zones,
        zones(&[("Ni-So", 1, true), ("Wi-Eo", 1, false)])
    );
    let record = converted.record("Si", "Wo");
    assert!(record.get("signalOrderedYields").is_none(), "{record}");
    assert_report_covers_every_change(&converted, &WAITING_LEFT, &phases);
}

#[test]
fn a_signal_group_that_is_never_green_stays_protected() {
    let phases = [(20, "rGr"), (3, "ryr"), (20, "rrG"), (3, "rry")];
    let converted = convert(&signalled(&CROSSING, &phases)).unwrap();
    assert_eq!(
        levels(&converted, &CROSSING, 0, &phases),
        [entry(ProtectedGroup, &[])]
    );
}

#[test]
fn the_next_green_yields_to_a_maneuver_that_may_still_wait_inside() {
    let phases = [(20, "GGr"), (3, "yyr"), (20, "rrG"), (3, "rry")];
    let converted = convert(&signalled(&WAITING_LEFT, &phases)).unwrap();
    // 横穿的直行与左转始终由红灯隔开，但左转可能还停在路口内，仍须让它。对向直行不在路口内
    // 等候，只保留互斥。
    assert_eq!(
        converted.gates(&WAITING_LEFT, 2).zones,
        zones(&[("Ni-So", 0, false), ("Si-Wo", 0, true)])
    );
    assert_eq!(
        levels(&converted, &WAITING_LEFT, 2, &phases),
        [entry(PermissiveGroup, &[(2, PermissiveGroup)])]
    );
    let record = converted.record("Wi", "Eo");
    assert_eq!(
        record["signalOrderedYields"],
        serde_json::json!([converted.id("Ni", "So")])
    );
    assert_eq!(
        record["yieldingGreens"],
        serde_json::json!([{
            "phase": "sumo:J:phase-2",
            "yieldTo": [converted.id("Si", "Wo")],
        }])
    );
    assert_report_covers_every_change(&converted, &WAITING_LEFT, &phases);
}

#[test]
fn a_maneuver_waiting_inside_yields_at_an_uncontrolled_gate_in_every_phase() {
    let turns = [
        waiting("Si", "Wo", &[1], &[2]),
        turn("Ni", "So", &[]),
        turn("Wi", "Eo", &[0, 1]),
    ];
    // 左转与它让的直行同相都是保护绿。让行在路口内进行，入口门保留来源的保护。
    let phases = [(20, "GGr"), (3, "yyr"), (20, "rrG"), (3, "rry")];
    let converted = convert(&signalled(&turns, &phases)).unwrap();
    assert_eq!(
        levels(&converted, &turns, 0, &phases),
        [
            entry(ProtectedGroup, &[(0, ProtectedGroup)]),
            Level {
                transition: 1,
                interpretation: Uncontrolled,
                greens: Vec::new(),
            }
        ]
    );
    assert_eq!(
        converted.gates(&turns, 0),
        Gates {
            declared: vec![0, 1],
            zones: zones(&[("Ni-So", 1, true), ("Wi-Eo", 1, false)])
        }
    );
    let record = converted.record("Si", "Wo");
    assert!(record["interiorGate"]["distanceMm"].is_u64(), "{record}");
    assert!(record.get("yieldingGreens").is_none(), "{record}");
}

#[test]
fn request_targets_missing_from_the_waiting_point_must_be_separated_by_red() {
    // 左转还让横穿的直行，内部等候点只列出对向直行。
    let turns = [
        Turn {
            from: "Si",
            to: "Wo",
            yields: &[1, 2],
            waits: Some(Waiting {
                approaching: &[1],
                occupied: &[2],
            }),
        },
        turn("Ni", "So", &[]),
        turn("Wi", "Eo", &[1]),
    ];
    let separated = [(20, "gGr"), (3, "yyr"), (20, "rrG"), (3, "rry")];
    let converted = convert(&signalled(&turns, &separated)).unwrap();
    assert_eq!(
        converted.gates(&turns, 0).zones,
        zones(&[("Ni-So", 1, true), ("Wi-Eo", 1, false)])
    );
    assert_eq!(
        converted.record("Si", "Wo")["signalOrderedYields"],
        serde_json::json!([converted.id("Wi", "Eo")])
    );

    let together = [(20, "gGr"), (3, "yyr"), (20, "grG"), (3, "yry")];
    let error = rejection(&signalled(&turns, &together));
    assert_eq!(
        error.model_fault().map(|(fault, _)| fault),
        Some(ModelFault::ContinuationApproachDiffers),
        "{error}"
    );
    assert_eq!(error.rejection().0, RejectionCode::SourceContinuation);
}

#[test]
fn an_uncontrolled_sibling_shares_the_signalled_stop_line() {
    // 右转不受控制，与受控的左转共用入口车道，让横穿的直行。
    let turns = [
        turn("Si", "Wo", &[]),
        turn("Si", "Eo", &[2]),
        turn("Wi", "Eo", &[0]),
    ];
    let phases = [(20, "G.r"), (3, "y.r"), (20, "r.G"), (3, "r.y")];
    let converted = convert(&signalled(&turns, &phases)).unwrap();
    assert_eq!(
        levels(&converted, &turns, 0, &phases),
        [entry(ProtectedGroup, &[(0, ProtectedGroup)])]
    );
    assert_eq!(
        levels(&converted, &turns, 1, &phases),
        [entry(Uncontrolled, &[])]
    );
    assert_eq!(
        converted.gates(&turns, 1).zones,
        zones(&[("Wi-Eo", 0, true)])
    );
    let relations = converted.revision.traffic().relations();
    let entry_lane = converted.route("Si", "Wo")[0];
    let stops: BTreeSet<_> = (0..3)
        .map(|raw| {
            let gate = relations
                .maneuver_gate(ManeuverGateOrdinal::from_raw(raw))
                .unwrap();
            gate.stop_line()
        })
        .filter(|&stop| relations.stop_line(stop).unwrap().edge() == entry_lane)
        .collect();
    assert_eq!(stops.len(), 1);
    assert!(
        relations
            .signal_group(SignalGroupOrdinal::from_raw(1))
            .is_some()
    );
}

/// 左转在路口内等对向直行，另有横穿的直行。
const WAITING_LEFT: [Turn; 3] = [
    waiting("Si", "Wo", &[1], &[2]),
    turn("Ni", "So", &[]),
    turn("Wi", "Eo", &[0, 1]),
];

#[test]
fn a_waiting_left_turn_leaves_once_the_oncoming_traffic_has_red() {
    let phases = [(6, "gGr"), (3, "yyr"), (20, "rrG"), (3, "rry")];
    let converted = convert(&signalled(&WAITING_LEFT, &phases)).unwrap();
    let gate = STOP_MM
        + converted.record("Si", "Wo")["interiorGate"]["distanceMm"]
            .as_u64()
            .unwrap() as u32;
    let left = converted.route("Si", "Wo");
    let oncoming = converted.route("Ni", "So");
    let start = |route, front_mm, speed_mm_s| Start {
        route,
        front_mm,
        speed_mm_s,
    };
    // 对向一列直行车从停止线依次起步，最后一辆赶不上绿灯。
    let seen = drive(
        &converted,
        &[
            start(&left, STOP_MM, 0),
            start(&oncoming, STOP_MM, 0),
            start(&oncoming, behind(STOP_MM), 0),
            start(&oncoming, behind(behind(STOP_MM)), 0),
            start(&oncoming, behind(behind(behind(STOP_MM))), 0),
            start(&oncoming, behind(behind(behind(behind(STOP_MM)))), 0),
        ],
        600,
    );
    let left_at = seen
        .iter()
        .position(|tick| tick[0].front_mm > gate)
        .expect("the waiting vehicle leaves");
    let waited = seen[..left_at]
        .iter()
        .filter(|tick| tick[0].speed_mm_s == 0 && tick[0].front_mm > STOP_MM)
        .count();
    assert!(waited >= 2, "{waited}");
    // 它离开时，对向仍有车停在红灯前，已驶入的都已越过相交处。
    let crossed = STOP_MM + 2 * HALF as u32 * 1_000;
    let (held, passed): (Vec<Seen>, Vec<Seen>) = seen[left_at][1..]
        .iter()
        .copied()
        .partition(|vehicle| !vehicle.completed && vehicle.front_mm <= STOP_MM);
    assert!(
        !held.is_empty() && !passed.is_empty(),
        "{:?}",
        seen[left_at]
    );
    assert!(
        passed
            .iter()
            .all(|vehicle| vehicle.completed || vehicle.front_mm > crossed - VEHICLE_MM),
        "{:?}",
        seen[left_at]
    );
    assert!(
        seen.last().unwrap().iter().all(|vehicle| vehicle.completed),
        "{:?}",
        seen.last()
    );
}

#[test]
fn a_waiting_left_turn_leaves_before_the_queue_that_gets_the_next_green() {
    let phases = [(9, "gGr"), (3, "yyr"), (40, "rrG"), (3, "rry")];
    let converted = convert(&signalled(&WAITING_LEFT, &phases)).unwrap();
    let gate = STOP_MM
        + converted.record("Si", "Wo")["interiorGate"]["distanceMm"]
            .as_u64()
            .unwrap() as u32;
    let left = converted.route("Si", "Wo");
    let oncoming = converted.route("Ni", "So");
    let crossing = converted.route("Wi", "Eo");
    let mut starts = vec![Start {
        route: &left,
        front_mm: STOP_MM,
        speed_mm_s: 0,
    }];
    for route in [&oncoming, &crossing] {
        let mut front_mm = STOP_MM;
        for _ in 0..5 {
            starts.push(Start {
                route,
                front_mm,
                speed_mm_s: 0,
            });
            front_mm = behind(front_mm);
        }
    }
    let seen = drive(&converted, &starts, 900);
    // 横向转绿时，左转车停在内部机动门前，还没有取得冲突区预约。
    let released = &seen[120];
    assert_eq!(released[0].speed_mm_s, 0, "{released:?}");
    assert!(
        (STOP_MM + 1..=gate).contains(&released[0].front_mm),
        "{released:?}"
    );
    let left_at = seen
        .iter()
        .position(|tick| tick[0].front_mm > gate)
        .expect("the waiting vehicle leaves");
    assert!(
        seen[left_at][6..]
            .iter()
            .all(|vehicle| vehicle.front_mm <= STOP_MM),
        "tick {left_at}: {:?}",
        seen[left_at]
    );
    assert!(
        seen.last().unwrap().iter().all(|vehicle| vehicle.completed),
        "{:?}",
        seen.last()
    );
}

#[test]
fn the_next_green_waits_for_the_last_vehicle_to_clear() {
    // 换相没有全红间隔。前一相位最后起步的车还在路口内时，横穿的一侧已经转绿。
    let phases = [(1, "rGr"), (1, "ryr"), (20, "rrG"), (3, "rry")];
    let converted = convert(&signalled(&WAITING_LEFT, &phases)).unwrap();
    let first = converted.route("Ni", "So");
    let next = converted.route("Wi", "Eo");
    let start = |route| Start {
        route,
        front_mm: STOP_MM,
        speed_mm_s: 0,
    };
    let seen = drive(&converted, &[start(&first), start(&next)], 600);
    // 先行车的车尾越过相交处的里程：两条直行在离停止线 13.75 m 处垂直相交，车宽 1.8 m。
    let cleared = STOP_MM + 13_750 + 900 + VEHICLE_MM;
    let mut held = 0;
    for (tick, row) in seen.iter().enumerate() {
        let [ahead, waiting] = row[..] else {
            unreachable!()
        };
        if !ahead.completed && ahead.front_mm < cleared {
            assert_eq!(waiting.front_mm, STOP_MM, "tick {tick}: {row:?}");
            held += usize::from(tick >= 20);
        }
    }
    assert!(held >= 5, "{held}");
    assert!(
        seen.last().unwrap().iter().all(|vehicle| vehicle.completed),
        "{:?}",
        seen.last()
    );
}

#[test]
fn queues_of_opposing_left_turns_clear_through_the_signal() {
    let ids = ["Si", "Wo", "No", "Ni", "Eo", "So"];
    let lanes: Vec<_> = ids.iter().map(|id| lane(id)).collect();
    let queues: [[&[usize]; 2]; 3] = [
        [&[0, 1], &[2, 3]],
        [&[0, 0, 1], &[2, 2, 3]],
        [&[0, 0, 1, 0], &[2, 2, 3, 2]],
    ];
    for waits in [false, true] {
        let turns = opposing_left_turns(waits);
        for phases in [
            &[(20, "gGgG"), (3, "yyyy"), (10, "rrrr")][..],
            &[
                (12, "gGgG"),
                (3, "gygy"),
                (6, "GrGr"),
                (3, "yryr"),
                (10, "rrrr"),
            ],
        ] {
            let network = signalled_network(&lanes, &turns, phases);
            let converted = convert(&network).unwrap();
            for queue in queues {
                let starts: Vec<_> = queue
                    .into_iter()
                    .flat_map(|side| {
                        side.iter().scan(STOP_MM, |front, &turn| {
                            let start = (turn, *front, 0);
                            *front = behind(*front);
                            Some(start)
                        })
                    })
                    .collect();
                assert_all_finish(&converted, &turns, &starts);
            }
        }
    }
}
