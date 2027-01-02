//! 停止线后移的合成用例。

use super::*;

/// 一条横穿车道从 `Si` 的停止线附近经过。`Si` 上的车头须比停止线早 `setback` 米才不会碰到横穿的
/// 车，负值表示停在停止线处已经避开。`keep` 是 `Si` 的长度。
fn crossing_before_the_stop_line(setback: f64, keep: f64) -> Vec<Lane> {
    let half_width = VEHICLE.width_m / 2.0;
    let y = -HALF + 0.5;
    let stop = y - half_width + setback;
    let mut lanes = vec![lane("Si"), lane("Wo"), lane("No")];
    lanes[0].shape = vec![[LANE, stop - keep], [LANE, stop]];
    lanes.push(Lane {
        id: "Bi",
        entry: true,
        shape: vec![[-HALF - ARM, y], [-HALF, y]],
    });
    lanes.push(Lane {
        id: "Bo",
        entry: false,
        shape: vec![[HALF, y], [HALF + ARM, y]],
    });
    lanes
}

/// 从横穿车道的停止线到横穿车车尾让开 `Si` 所在直线时，车尾驶过的距离。
const LANE_CROSSING_MM: u32 = ((HALF + LANE + 0.9) * 1_000.0) as u32;

const FROM_SI: [Turn; 3] = [
    turn("Si", "Wo", &[2]),
    turn("Si", "No", &[2]),
    turn("Bi", "Bo", &[]),
];

/// 同 [`FROM_SI`]，但来源让左转在路口内等候。
const WAITING_FROM_SI: [Turn; 3] = [
    waiting("Si", "Wo", &[2], &[]),
    turn("Si", "No", &[2]),
    turn("Bi", "Bo", &[]),
];

/// `Si` 上只有一条直行机动，横穿的一方让它先行。
fn priority_network(setback: f64, keep: f64) -> SumoNetwork {
    let mut lanes = crossing_before_the_stop_line(setback, keep);
    lanes.retain(|lane| lane.id != "Wo");
    network(&lanes, &[turn("Si", "No", &[]), turn("Bi", "Bo", &[0])])
}

fn setback_mm(converted: &Converted, from: &str, to: &str) -> Option<u64> {
    let record = converted.record(from, to);
    record.get("stopLineSetbackMm").map(|mm| {
        mm.as_u64()
            .unwrap_or_else(|| panic!("invalid setback {mm}"))
    })
}

fn published_length_mm(converted: &Converted, lane: &str) -> u64 {
    let ordinal = edge_ordinal(&converted.revision, &edge_key(&format!("sumo:{lane}_0"))).unwrap();
    let lengths = converted.revision.traffic().lane_lengths_millimetres();
    u64::from(lengths[ordinal.index()])
}

fn fault(error: &crate::Error) -> Option<CheckFault> {
    error.check_fault().map(|(fault, _)| fault)
}

#[test]
fn a_stop_line_moves_back_just_far_enough_to_clear_the_first_contact() {
    // 停止线已经早于最早可能的接触时不移动。
    let clear = convert(&network(
        &crossing_before_the_stop_line(-0.2, ARM),
        &FROM_SI,
    ))
    .unwrap();
    let kept_mm = published_length_mm(&clear, "Si");
    for turn in &FROM_SI {
        assert_eq!(setback_mm(&clear, turn.from, turn.to), None);
    }

    for needed in [0.05, 0.4, 1.9, 2.9] {
        let network = network(&crossing_before_the_stop_line(needed, ARM), &FROM_SI);
        let converted = convert(&network).unwrap_or_else(|error| panic!("{needed}: {error}"));
        let moved = setback_mm(&converted, "Si", "Wo").expect("moved stop line");
        let needed_mm = (needed * 1_000.0).round() as u64;
        assert!(
            (needed_mm..=needed_mm + 20).contains(&moved),
            "{needed}: moved {moved} mm"
        );
        // 共用入口车道的机动共用移动以后的停止线，其他入口车道的停止线不动。
        assert_eq!(setback_mm(&converted, "Si", "No"), Some(moved));
        assert_eq!(setback_mm(&converted, "Bi", "Bo"), None);
        assert!(kept_mm.abs_diff(published_length_mm(&converted, "Si") + moved) <= 2);
        // 门仍在停止线处，冲突关系仍绑定到它。
        for index in [0, 1] {
            assert_eq!(
                converted.gates(&FROM_SI, index),
                Gates {
                    declared: vec![0],
                    zones: zones(&[("Bi-Bo", 0, true)])
                }
            );
        }
    }
}

#[test]
fn a_stop_line_that_would_have_to_move_more_than_three_metres_stays() {
    let error = rejection(&network(&crossing_before_the_stop_line(3.1, ARM), &FROM_SI));
    assert_eq!(
        fault(&error),
        Some(CheckFault::PassageReachesGate),
        "{error}"
    );
    assert_eq!(error.rejection().0, RejectionCode::ConflictPassage);

    // 所需的距离接近 3 m 时，另留的余量只占剩下的部分。
    for needed in [2.989, 2.990, 2.997] {
        let converted = convert(&priority_network(needed, ARM))
            .unwrap_or_else(|error| panic!("{needed}: {error}"));
        assert_eq!(setback_mm(&converted, "Si", "No"), Some(3_000), "{needed}");
    }
    let error = rejection(&priority_network(3.001, ARM));
    assert_eq!(
        fault(&error),
        Some(CheckFault::PassageReachesGate),
        "{error}"
    );
}

#[test]
fn a_signal_controlled_stop_line_never_moves() {
    let lanes = crossing_before_the_stop_line(0.4, ARM);
    let phases = [(30, "gg."), (30, "rr.")];
    let error = rejection(&signalled_network(&lanes, &FROM_SI, &phases));
    assert_eq!(
        fault(&error),
        Some(CheckFault::PassageReachesGate),
        "{error}"
    );

    // 只有横穿的一方受控制时，让行一方的停止线照常移动。
    let phases = [(30, "..G"), (30, "..r")];
    let converted = convert(&signalled_network(&lanes, &FROM_SI, &phases)).unwrap();
    assert!((400..=420).contains(&setback_mm(&converted, "Si", "Wo").unwrap()));
}

#[test]
fn a_stop_line_moves_back_whichever_side_the_source_lets_go_first() {
    let mut lanes = crossing_before_the_stop_line(0.4, ARM);
    lanes.retain(|lane| lane.id != "Wo");
    // 横穿的一方让行；来源没有给出先后，编为占用互斥。
    for yields in [&[0][..], &[]] {
        let turns = [turn("Si", "No", &[]), turn("Bi", "Bo", yields)];
        let converted = convert(&network(&lanes, &turns)).unwrap();
        assert!((400..=420).contains(&setback_mm(&converted, "Si", "No").unwrap()));
        assert_eq!(setback_mm(&converted, "Bi", "Bo"), None);
        assert_eq!(converted.zone_count(), 1);
    }
}

#[test]
fn a_move_that_leads_to_another_rejection_reports_the_first_one() {
    // 移动以后入口车道不得短于后轴到车头的 3.9 m，否则车头停在门前的位置没有证据。接触只早于
    // 停止线几毫米时也只移这么多，不多占车道。
    for (needed, enough, short) in [(0.4, 4.5, 4.2), (0.002, 3.94, 3.9)] {
        let converted = convert(&priority_network(needed, enough))
            .unwrap_or_else(|error| panic!("{needed}: {error}"));
        let moved = setback_mm(&converted, "Si", "No").expect("moved stop line");
        let needed_mm = (needed * 1_000.0) as u64;
        assert!(
            (needed_mm..=needed_mm + 20).contains(&moved),
            "{needed}: moved {moved} mm"
        );
        let error = rejection(&priority_network(needed, short));
        assert_eq!(
            fault(&error),
            Some(CheckFault::PassageReachesGate),
            "{error}"
        );
    }
}

#[test]
fn a_maneuver_without_room_for_an_interior_gate_waits_at_the_stop_line() {
    // 接触在停止线之前，或在它之后不到最短弦长处，路口内都没有可设门的位置。
    for (needed, setback) in [(0.4, Some(400..=420)), (-0.05, None)] {
        let network = network(
            &crossing_before_the_stop_line(needed, ARM),
            &WAITING_FROM_SI,
        );
        let converted = convert(&network).unwrap_or_else(|error| panic!("{needed}: {error}"));
        let moved = setback_mm(&converted, "Si", "Wo");
        match setback {
            Some(range) => assert!(range.contains(&moved.unwrap()), "{moved:?}"),
            None => assert_eq!(moved, None),
        }
        assert_eq!(setback_mm(&converted, "Si", "No"), moved);
        // 冲突关系绑定到停止线处的门，连接不切开。
        for index in [0, 1] {
            assert_eq!(
                converted.gates(&WAITING_FROM_SI, index),
                Gates {
                    declared: vec![0],
                    zones: zones(&[("Bi-Bo", 0, true)])
                }
            );
        }
        // 报告给出改变等候位置的机动，来源等候点在内部车道中点。
        let record = converted.record("Si", "Wo");
        assert!(record.get("interiorGate").is_none(), "{record}");
        assert_eq!(record["connectors"].as_array().unwrap().len(), 1);
        let stop = -HALF + 0.5 - VEHICLE.width_m / 2.0 + needed;
        let source_mm = length(&[[LANE, stop], [-HALF, LANE]]) * 500.0;
        let reported = record["stopLineWait"]["sourceWaitingPointMm"].as_f64();
        assert!((reported.unwrap() - source_mm).abs() <= 2.0, "{record}");
        assert!(converted.record("Si", "No").get("stopLineWait").is_none());
    }

    // 接触再晚一些，照常在路口内等候。
    let network = network(&crossing_before_the_stop_line(-0.5, ARM), &WAITING_FROM_SI);
    let converted = convert(&network).unwrap();
    assert_eq!(
        converted.gates(&WAITING_FROM_SI, 0),
        Gates {
            declared: vec![0, 1],
            zones: zones(&[("Bi-Bo", 1, true)])
        }
    );
    let record = converted.record("Si", "Wo");
    assert!(record.get("interiorGate").is_some(), "{record}");
    assert!(record.get("stopLineWait").is_none(), "{record}");
}

#[test]
fn waiting_at_the_stop_line_does_not_extend_how_far_it_may_move() {
    let lanes = crossing_before_the_stop_line(3.1, ARM);
    let error = rejection(&network(&lanes, &WAITING_FROM_SI));
    assert_eq!(
        fault(&error),
        Some(CheckFault::PassageReachesGate),
        "{error}"
    );
    assert_eq!(error.rejection().0, RejectionCode::ConflictPassage);
}

#[test]
fn a_signalled_junction_without_room_for_an_interior_gate_is_rejected() {
    // 等候的机动自己不受控制、只有横穿的一方受控制时也一样。
    for phases in [[(30, "ggr"), (30, "rrG")], [(30, "..G"), (30, "..r")]] {
        for needed in [0.4, -0.05] {
            let lanes = crossing_before_the_stop_line(needed, ARM);
            let error = rejection(&signalled_network(&lanes, &WAITING_FROM_SI, &phases));
            assert_eq!(error.rejection().0, RejectionCode::InteriorGate, "{error}");
            assert_eq!(error.rejection().1.len(), 2);
        }
    }
}

#[test]
fn a_vehicle_waits_at_the_moved_stop_line_while_the_others_pass_in_front_of_it() {
    for turns in [&FROM_SI, &WAITING_FROM_SI] {
        assert_waits_at_the_moved_stop_line(turns);
    }
}

fn assert_waits_at_the_moved_stop_line(turns: &[Turn; 3]) {
    let lanes = crossing_before_the_stop_line(1.9, ARM);
    let converted = convert(&network(&lanes, turns)).unwrap();
    let moved = setback_mm(&converted, "Si", "Wo").unwrap() as u32;
    let stop = STOP_MM - moved;
    let routes = (turns.each_ref()).map(|turn| converted.route(turn.from, turn.to));
    let car = |route: usize, front_mm| Start {
        route: &routes[route],
        front_mm,
        speed_mm_s: 5_000,
    };
    // 横穿的两辆车先到，让行的左转车和它后面的直行车依次等候。
    let cars = [
        car(0, stop - 12_000),
        car(1, behind(stop - 12_000)),
        car(2, STOP_MM - 8_000),
        car(2, behind(STOP_MM - 8_000)),
    ];
    let seen = drive(&converted, &cars, 1_200);
    let last_crosses = seen
        .iter()
        .position(|tick| tick[3].front_mm > STOP_MM + VEHICLE_MM + LANE_CROSSING_MM)
        .expect("crossing traffic passes");
    assert!(
        seen[..last_crosses]
            .iter()
            .all(|tick| tick[0].front_mm <= stop && tick[1].front_mm < stop),
        "a vehicle passed the moved stop line early"
    );
    assert!(
        seen.iter()
            .any(|tick| tick[0].speed_mm_s == 0 && tick[0].front_mm + 1_000 > stop),
        "no vehicle waited at the moved stop line"
    );
    let last = seen.last().unwrap();
    assert!(last.iter().all(|car| car.completed), "{last:?}");
}

/// 多个来源组一起转换时，一组后移停止线以后已经成立，另一组因别的原因被拒。报告的是后者：按前者
/// 重选连接改不了后者，还会使前者的拒绝盖住真正的原因。
#[test]
fn a_moved_stop_line_does_not_hide_why_another_junction_is_rejected() {
    // 路口 J 的两条并行直行，车道边缘恰好相接，不能证明互不接触。
    let touching = 3.2;
    let parallel: Vec<Lane> = [("Ai", "Ao", 0.0), ("Ci", "Co", touching)]
        .into_iter()
        .flat_map(|(from, to, y)| {
            let far = HALF + ARM;
            [
                Lane {
                    id: from,
                    entry: true,
                    shape: vec![[-far, y], [-HALF, y]],
                },
                Lane {
                    id: to,
                    entry: false,
                    shape: vec![[HALF, y], [far, y]],
                },
            ]
        })
        .collect();
    let straight = [turn("Ai", "Ao", &[]), turn("Ci", "Co", &[])];
    let blocked = || Site {
        id: "J",
        origin: [300.0, 0.0],
        lanes: &parallel,
        turns: &straight,
        phases: &[],
    };
    let crossing = crossing_before_the_stop_line(0.4, ARM);
    let moved = || Site {
        id: "K",
        origin: [0.0; 2],
        lanes: &crossing,
        turns: &FROM_SI,
        phases: &[],
    };
    let converted = convert(&network_of(&[moved()])).unwrap();
    assert!(setback_mm(&converted, "Si", "Wo").is_some());
    let alone = rejection(&network_of(&[blocked()]));
    assert_eq!(alone.rejection().0, RejectionCode::InteractionUnproven);

    let together = rejection(&network_of(&[blocked(), moved()]));
    assert_eq!(together.rejection(), alone.rejection(), "{together}");
}

/// 多个来源组在同一轮都有停止线之前的接触时，不能转换的一组仍报告它单独转换时的拒绝，与路口的
/// 先后无关。
#[test]
fn contacts_found_together_keep_the_rejection_of_their_own_junction() {
    let crossing = crossing_before_the_stop_line(0.4, ARM);
    let straight = [turn("Ti", "To", &[]), turn("Ci", "Co", &[0])];
    // 另一组的停止线须后移 3 m 以上，或者后移以后入口车道过短。
    for (needed, keep) in [(3.1, ARM), (0.4, 4.2)] {
        let mut lanes = crossing_before_the_stop_line(needed, keep);
        lanes.retain(|lane| lane.id != "Wo");
        for lane in &mut lanes {
            lane.id = match lane.id {
                "Si" => "Ti",
                "No" => "To",
                "Bi" => "Ci",
                _ => "Co",
            };
        }
        for [moved, blocked] in [["J", "K"], ["K", "J"]] {
            let moved = Site {
                id: moved,
                origin: [0.0; 2],
                lanes: &crossing,
                turns: &FROM_SI,
                phases: &[],
            };
            let blocked = || Site {
                id: blocked,
                origin: [300.0, 0.0],
                lanes: &lanes,
                turns: &straight,
                phases: &[],
            };
            let alone = rejection(&network_of(&[blocked()]));
            assert_eq!(fault(&alone), Some(CheckFault::PassageReachesGate));
            let together = rejection(&network_of(&[moved, blocked()]));
            assert_eq!(fault(&together), fault(&alone), "{needed}: {together}");
            assert_eq!(together.rejection(), alone.rejection(), "{needed}");
        }
    }
}
