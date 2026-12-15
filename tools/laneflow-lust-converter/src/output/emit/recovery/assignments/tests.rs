use super::*;

fn pools(first: u8) -> [(&'static str, Vec<u8>); 3] {
    [
        ("a", (0..first).collect()),
        ("b", (0..8).collect()),
        ("c", (0..8).collect()),
    ]
}

fn reject(fault: ModelFault, why: &str) -> Error {
    fault.because(why)
}

fn failed(why: &str) -> Error {
    ModelFault::RecoveryComponentRejected.because(why)
}

fn kind(error: &Error) -> ModelFault {
    error.model_fault().expect("model fault").0
}

fn trial_number(choices: &[(&str, &u8)]) -> usize {
    let &[("a", &a), ("b", &b), ("c", &c)] = choices else {
        panic!("unexpected assignment {choices:?}");
    };
    1 + usize::from(a) * 64 + usize::from(b) * 8 + usize::from(c)
}

#[test]
fn rank_sum_visits_each_ragged_assignment_once_in_stable_order() {
    let sizes = [3, 1, 2, 4];
    let mut expected = vec![];
    for a in 0..3 {
        for b in 0..2 {
            for c in 0..4 {
                expected.push([a, 0, b, c]);
            }
        }
    }
    expected.sort_by_key(|v| (v.iter().sum::<usize>(), *v));
    let mut indices = [0; 4];
    for next in &expected[1..] {
        advance_rank_sum(&mut indices, &sizes);
        assert_eq!(&indices, next);
    }
}

#[test]
fn a_first_branch_failure_can_change_slow_indices_within_the_remaining_budget() {
    let mut budget = AssignmentBudget {
        used: MAX_ASSIGNMENTS - 4,
        ..Default::default()
    };
    let mut visited = Vec::new();
    let chosen = select_retained(
        &pools(8),
        &BTreeMap::from([("c", "a")]),
        &mut budget,
        reject,
        |choices| {
            let &[("a", &a), ("b", &b), ("c", &c)] = choices else {
                unreachable!()
            };
            assert_eq!(a, c);
            visited.push([a, b]);
            if a == 1 {
                Ok(vec![1])
            } else {
                Err(CheckFault::BranchMeetingsChanged.because("changed split"))
            }
        },
    )
    .unwrap();
    // 末两次为资格与终验，独立计数。配对的两条边始终共用一个索引。
    assert_eq!(visited, [[0, 0], [0, 1], [1, 0], [1, 0], [1, 0]]);
    assert_eq!(chosen["a"], 1);
    assert_eq!(budget.used, MAX_ASSIGNMENTS - 1);
}

#[test]
fn failed_branch_search_distinguishes_exhaustion_from_unvisited_choices() {
    for first in [4, 5] {
        let mut budget = AssignmentBudget::default();
        let mut seen = BTreeSet::new();
        let error = select_retained(
            &pools(first),
            &BTreeMap::new(),
            &mut budget,
            reject,
            |choices| {
                let number = trial_number(choices);
                assert!(seen.insert(number));
                if first == 4 {
                    assert_eq!(number, seen.len());
                }
                Err(CheckFault::BranchMeetingsChanged.because("changed merge"))
            },
        )
        .unwrap_err();
        assert_eq!(budget.used, MAX_ASSIGNMENTS);
        assert_eq!(budget.stop == Stop::PoolRejected, first == 4);
        let expected = if first == 4 {
            ModelFault::RecoveryPoolRejected
        } else {
            ModelFault::AssignmentBudget
        };
        assert_eq!(kind(&error), expected);
    }
}

#[test]
fn a_pool_with_an_undecided_assignment_is_not_reported_as_exhausted() {
    for (trial, fault, code) in [
        (
            CheckFault::RecoveredOverlapNew,
            ModelFault::RecoveryPoolRejected,
            crate::RejectionCode::RecoveryExhausted,
        ),
        (
            CheckFault::RecoveredShapeBudget,
            ModelFault::RecoveryPoolUndecided,
            crate::RejectionCode::RecoveryBudget,
        ),
    ] {
        let mut budget = AssignmentBudget::default();
        let mut first = true;
        let error = select_retained(
            &[("a", vec![0, 1])],
            &BTreeMap::new(),
            &mut budget,
            reject,
            |_| {
                // 只有第一个赋值没有结论，最后一个赋值是确定的拒绝。
                if std::mem::take(&mut first) {
                    Err(trial.because("first"))
                } else {
                    Err(CheckFault::RecoveredShapeUnproven.because("second"))
                }
            },
        )
        .unwrap_err();
        assert!(budget.stop == Stop::PoolRejected);
        assert_eq!(kind(&error), fault);
        assert_eq!(error.rejection().0, code);
    }
}

fn first_256_fail(first: u8) -> Error {
    let mut calls = 0;
    let mut budget = AssignmentBudget::default();
    let error = select_retained(
        &pools(first),
        &BTreeMap::new(),
        &mut budget,
        reject,
        |choices| {
            calls += 1;
            assert_eq!(trial_number(choices), calls);
            if calls == 257 {
                Ok(vec![1, 2, 3])
            } else {
                Err(failed(&format!("short chord in trial {calls}")))
            }
        },
    )
    .unwrap_err();
    assert_eq!(calls, 256);
    assert_eq!(budget.stop == Stop::PoolRejected, first == 4);
    error
}

#[test]
fn exactly_256_failed_assignments_exhaust_the_retained_pool() {
    let error = first_256_fail(4);
    assert_eq!(kind(&error), ModelFault::RecoveryPoolRejected);
    // 说明文字带上最后一次试编的原因。
    assert!(error.to_string().ends_with("short chord in trial 256"));
}

#[test]
fn budget_stops_before_an_unvisited_successful_assignment() {
    let error = first_256_fail(8);
    assert_eq!(kind(&error), ModelFault::AssignmentBudget);
    assert!(error.to_string().ends_with("short chord in trial 256"));
}

#[test]
fn last_allowed_assignment_is_qualified_and_verified() {
    let mut calls = 0;
    let selected = select_retained(
        &pools(8),
        &BTreeMap::new(),
        &mut AssignmentBudget::default(),
        reject,
        |choices| {
            calls += 1;
            let trial = trial_number(choices);
            assert_eq!(trial, calls.min(256));
            if trial == 256 {
                Ok(vec![1, 2, 3])
            } else {
                Err(failed("short chord"))
            }
        },
    )
    .unwrap();
    assert_eq!(calls, 258); // 第 256 次成功，同一赋值再编译两次。
    assert_eq!([selected["a"], selected["b"], selected["c"]], [3, 7, 7]);
}

#[test]
fn joint_search_cannot_change_a_neighbors_independent_strict_winner() {
    for order in [["a", "b", "c", "d"], ["d", "c", "b", "a"]] {
        let mut pools = order.into_iter().map(|id| (id, vec![0_u8, 1])).collect();
        let mut total = AssignmentBudget::default();
        let mut qualified = 0;
        freeze_neighbors(
            &mut pools,
            &BTreeSet::from(["c"]),
            |seed| {
                let group = match seed {
                    "a" | "d" => ["a", "d"],
                    "b" | "c" => ["b", "c"],
                    _ => unreachable!(),
                };
                Ok(Component {
                    failed: BTreeSet::from(group),
                    ..Default::default()
                })
            },
            |_, independent| {
                qualified += 1;
                select_retained(
                    independent,
                    &BTreeMap::new(),
                    &mut total,
                    reject,
                    |choices| {
                        let &[("a", &a), ("d", &d)] = choices else {
                            panic!("only the original strict neighbor may be frozen")
                        };
                        if a == 1 && d == 0 {
                            Ok(vec![a, d])
                        } else {
                            Err(failed("original trial"))
                        }
                    },
                )
            },
        )
        .unwrap();
        assert_eq!((qualified, total.used), (1, 3));
        assert_eq!(pools["a"], [1]);
        assert_eq!(pools["d"], [0]);
        assert_eq!(pools["b"], [0, 1]);
        let pools = pools.into_iter().collect::<Vec<_>>();
        let chosen = select_retained(&pools, &BTreeMap::new(), &mut total, reject, |choices| {
            let &[("a", &a), ("b", &b), ("c", &c), ("d", &d)] = choices else {
                panic!("unexpected component")
            };
            // 联编若能更换 a 或 d，会更早接受另一项。
            if a == 0 || d == 1 || b == 1 {
                Ok(vec![a, b, c, d])
            } else {
                Err(failed("joint trial"))
            }
        })
        .unwrap();
        assert_eq!(total.used, 6);
        assert_eq!(
            [chosen["a"], chosen["b"], chosen["c"], chosen["d"]],
            [1, 1, 0, 0]
        );
    }
}

#[test]
fn independent_qualification_spends_the_same_assignment_budget() {
    let mut total = AssignmentBudget {
        used: MAX_ASSIGNMENTS - 1,
        ..Default::default()
    };
    let mut pools = BTreeMap::from([("a", vec![0_u8]), ("b", vec![1])]);
    freeze_neighbors(
        &mut pools,
        &BTreeSet::from(["b"]),
        |id| Ok(Component::seed(id)),
        |_, independent| {
            select_retained(independent, &BTreeMap::new(), &mut total, reject, |_| {
                Ok(vec![1])
            })
        },
    )
    .unwrap();
    assert_eq!(total.used, MAX_ASSIGNMENTS);
    let error = select_retained(
        &pools.into_iter().collect::<Vec<_>>(),
        &BTreeMap::new(),
        &mut total,
        reject,
        |_| panic!("joint search must not replenish the assignment budget"),
    )
    .unwrap_err();
    assert_eq!(kind(&error), ModelFault::AssignmentBudget);
}

#[test]
fn paired_choices_advance_together_across_independent_edges() {
    let mut attempts = AssignmentBudget::default();
    let selected = select_retained(
        &pools(8),
        &BTreeMap::from([("c", "a")]),
        &mut attempts,
        reject,
        |choices| {
            let &[("a", &a), ("b", &b), ("c", &c)] = choices else {
                unreachable!()
            };
            assert_eq!(a, c);
            if a == 7 && b == 7 {
                Ok(vec![1])
            } else {
                Err(failed("next pair"))
            }
        },
    )
    .unwrap();
    assert_eq!(attempts.used, 64);
    assert_eq!(selected["c"], 7);
}

#[test]
fn paired_retry_uses_the_remaining_budget_and_never_hides_verification_drift() {
    let mut budget = AssignmentBudget {
        used: MAX_ASSIGNMENTS - 2,
        ..Default::default()
    };
    let _ = select_retained(
        &[("a", vec![0])],
        &BTreeMap::new(),
        &mut budget,
        reject,
        |_| Err(failed("original assignment")),
    )
    .unwrap_err();
    assert!(budget.stop == Stop::PoolRejected);
    let pairs = [("a", vec![0, 1]), ("b", vec![0, 1])];
    let followers = BTreeMap::from([("b", "a")]);
    let error = select_retained(&pairs, &followers, &mut budget, reject, |choices| {
        assert_eq!(choices, [("a", &0), ("b", &0)]);
        Err(failed("first pair"))
    })
    .unwrap_err();
    assert_eq!(kind(&error), ModelFault::AssignmentBudget);
    assert!(budget.stop != Stop::PoolRejected);

    let mut budget = AssignmentBudget::default();
    let mut bytes = 0;
    let error = select_retained(&pairs, &followers, &mut budget, reject, |_| {
        bytes += 1;
        Ok(vec![bytes])
    })
    .unwrap_err();
    assert_eq!(kind(&error), ModelFault::RecoveryResultUnstable);
    assert!(budget.stop == Stop::VerificationFailed);
}

#[test]
fn each_optional_pair_can_remain_independent_with_the_same_assignment_budget() {
    let fixed = BTreeMap::from([("f", "e")]);
    let optional = BTreeMap::from([("b", "a"), ("d", "c")]);
    let mut pools = [
        ("a", vec![0]),
        ("b", vec![0]),
        ("c", vec![0]),
        ("d", vec![0]),
        ("e", vec![3]),
        ("f", vec![3]),
    ];
    let original = pools.clone();
    let paired = BTreeMap::from([
        ("a", vec![1]),
        ("b", vec![1]),
        ("c", vec![2]),
        ("d", vec![2]),
    ]);
    for (winner, remaining, attempts) in [
        ([1, 2], 3, 1),
        ([1, 0], 3, 2),
        ([0, 2], 3, 3),
        ([0, 2], 2, 2),
        ([0, 0], 3, 3),
    ] {
        let mut budget = AssignmentBudget {
            used: MAX_ASSIGNMENTS - remaining,
            ..Default::default()
        };
        let mut visited = Vec::new();
        let result = select_pairings(
            &mut pools,
            &fixed,
            paired.clone(),
            &optional,
            &mut budget,
            |changed| {
                Ok(Component {
                    failed: original.iter().map(|&(id, _)| id).collect(),
                    edges: changed.clone(),
                    ..Default::default()
                })
            },
            |component, pools, followers, budget| {
                let sides = [pools[0].1[0], pools[2].1[0]];
                visited.push(sides);
                assert_eq!(followers["f"], "e");
                for ((&last, &first), &value) in optional.iter().zip(&sides) {
                    assert_eq!(followers.contains_key(last), value != 0);
                    assert_eq!(component.edges.contains(first), value != 0);
                    assert_eq!(component.edges.contains(last), value != 0);
                }
                select_retained(pools, followers, budget, reject, |choices| {
                    let values: Vec<_> = choices.iter().map(|(_, value)| **value).collect();
                    assert_eq!(values, [sides[0], sides[0], sides[1], sides[1], 3, 3]);
                    if sides == winner {
                        Ok(vec![1])
                    } else {
                        Err(failed("wrong pairing"))
                    }
                })
            },
        );
        assert_eq!(pools, original);
        assert_eq!(visited, [[1, 2], [1, 0], [0, 2]][..attempts]);
        assert_eq!(budget.used, MAX_ASSIGNMENTS - remaining + attempts);
        if remaining == 2 {
            assert_eq!(kind(&result.unwrap_err()), ModelFault::AssignmentBudget);
            assert!(budget.stop != Stop::PoolRejected);
        } else if winner == [0, 0] {
            assert_eq!(kind(&result.unwrap_err()), ModelFault::RecoveryPoolRejected);
            assert!(budget.stop == Stop::PoolRejected);
        } else {
            let selected = result.unwrap();
            assert_eq!([selected["a"], selected["c"]], winner);
        }
    }
}

#[test]
fn strict_recompilation_failures_propagate_before_shape_retry_even_on_the_last_assignment() {
    for (at, drift, used) in [
        (2, false, 0),
        (3, false, 0),
        (2, true, 0),
        (3, true, MAX_ASSIGNMENTS - 1),
    ] {
        let mut budget = AssignmentBudget {
            used,
            ..Default::default()
        };
        let mut calls = 0;
        let error = select_retained(
            &[("a", vec![0, 1])],
            &BTreeMap::new(),
            &mut budget,
            reject,
            |_| {
                calls += 1;
                if calls != at {
                    Ok(vec![1])
                } else if drift {
                    Ok(vec![2])
                } else {
                    Err(failed("recompile error"))
                }
            },
        )
        .unwrap_err();
        assert_eq!(calls, at);
        assert_eq!(budget.used, used + 1);
        let original = error.to_string();
        assert_eq!(
            budget.allow_shape_retry(error).unwrap_err().to_string(),
            original
        );
    }
}

#[test]
fn failed_full_external_search_is_not_retried() {
    let budget = AssignmentBudget {
        stop: Stop::ExternalSearchFailed,
        ..Default::default()
    };
    assert!(matches!(
        budget.allow_shape_retry(CheckFault::RecoveredShapeBudget.because("bounded edge search")),
        Err(Error::Validation {
            fault: CheckFault::RecoveredShapeBudget,
            ..
        })
    ));
}

fn missing_lane() -> Error {
    CheckFault::LocalNeighborMissing.because("outside")
}

#[test]
fn missing_pair_neighbors_do_not_spend_the_last_assignment_or_prove_exhaustion() {
    let ids = ["a", "b", "c", "d"];
    let optional = BTreeMap::from([("b", "a"), ("d", "c")]);
    for succeeds in [true, false] {
        let mut budget = AssignmentBudget {
            used: MAX_ASSIGNMENTS - 1,
            ..Default::default()
        };
        let mut calls = 0;
        let result = select_pairings(
            &mut ids.map(|id| (id, vec![0])),
            &BTreeMap::new(),
            ids.map(|id| (id, vec![1])).into(),
            &optional,
            &mut budget,
            |changed| {
                let mut component = Component {
                    failed: ids.into(),
                    ..Default::default()
                };
                // 全配对带入一条没有候选池的新缺边；只配第一对时缺局部邻道。
                if changed.len() == 4 {
                    component.failed.insert("extra");
                    Ok(component)
                } else if changed.contains("a") {
                    Err(missing_lane())
                } else {
                    Ok(component)
                }
            },
            |_, pools, followers, budget| {
                select_retained(pools, followers, budget, reject, |choices| {
                    calls += 1;
                    assert_eq!(choices, [("a", &0), ("b", &0), ("c", &1), ("d", &1)]);
                    if succeeds {
                        Ok(vec![1])
                    } else {
                        Err(failed("rejected"))
                    }
                })
            },
        );
        assert_eq!(budget.used, MAX_ASSIGNMENTS);
        if succeeds {
            assert!(result.is_ok());
            assert_eq!(calls, 3);
        } else {
            assert_eq!(calls, 1);
            assert!(budget.stop == Stop::PairingUnavailable);
            let error = result.unwrap_err();
            assert_eq!(kind(&error), ModelFault::PairingUnavailable);
            assert!(error.to_string().contains(": 2/3 subsets"), "{error}");
        }
    }
}

#[test]
fn one_missing_neighbor_does_not_block_eight_other_pairs_in_the_signal_group() {
    let checks = qualify_signal_group_pairs(9, 1..9);
    assert_eq!(checks, [(18, true), (16, true), (2, true), (16, false)]);
}

#[test]
fn a_preflighted_pair_can_still_compile_after_the_last_preflight() {
    let checks = qualify_signal_group_pairs(47, 0..1);
    assert_eq!(checks[2], (2, false));
    assert_eq!(checks.len(), MAX_PAIRING_SUBSETS);
    assert_eq!(checks.iter().filter(|&&(_, missing)| !missing).count(), 1);
}

fn qualify_signal_group_pairs(pair_count: u32, usable: std::ops::Range<u32>) -> Vec<(usize, bool)> {
    use crate::output::model::{
        Centerline, LaneEdge, ManeuverGate, Movement, Parking, SignalControl, SignalGroup,
        SpatialEdge, StopLine, Units,
    };
    use crate::sumo::net::{Crossing, PassengerAccess};

    let mut traffic = TrafficPackage {
        format_version: "1",
        units: Units {
            distance: "m",
            time: "s",
        },
        lane_graph: LaneGraph { edges: Vec::new() },
        junctions: Vec::new(),
        movements: Vec::new(),
        maneuver_paths: Vec::new(),
        vehicle_profiles: Vec::new(),
        signals: Signals {
            stop_lines: Vec::new(),
            maneuver_gates: Vec::new(),
            groups: vec![SignalGroup { id: "group".into() }],
            controllers: Vec::new(),
        },
        parking: Parking {
            areas: Vec::new(),
            spaces: Vec::new(),
        },
        dropped_point_stub_edges: 0,
    };
    let mut spatial = Vec::new();
    let mut add_lane = |id: &str, length: f64, x: f64, z: f64| {
        traffic.lane_graph.edges.push(LaneEdge {
            id: id.into(),
            length,
            speed_limit: 3.,
            road: None,
            index: 0,
            width: 1.,
            passenger: PassengerAccess {
                allowed: true,
                change_left: Crossing::Allowed,
                change_right: Crossing::Allowed,
            },
        });
        spatial.push(SpatialEdge {
            traffic_edge_id: id.into(),
            centerline: Centerline {
                points: vec![[x, 0., z], [x, 0., z + length]],
            },
            source_end_before_weld: None,
        });
    };
    for n in 0..pair_count {
        let lanes = ["entry", "a", "b", "exit"].map(|part| format!("{part}{n}"));
        for (id, z) in lanes.iter().zip([0., 2., 4., 6.]) {
            add_lane(id, 2., f64::from(n) * 10., z);
        }
        if !usable.contains(&n) {
            add_lane(&format!("extra{n}"), 0.05, f64::from(n) * 10. + 0.2, 3.);
        }
        let [entry, a, b, exit] = lanes;
        let path = format!("path{n}");
        let movement = format!("movement{n}");
        let stop = format!("stop{n}");
        traffic.signals.stop_lines.push(StopLine {
            id: stop.clone(),
            edge_id: entry.clone(),
            location: "end",
        });
        traffic.signals.maneuver_gates.push(ManeuverGate {
            id: format!("gate{n}"),
            maneuver_path_id: path.clone(),
            transition_index: 0,
            stop_line_id: stop,
            signal_control: SignalControl::Group {
                group_id: "group".into(),
            },
        });
        traffic.movements.push(Movement {
            id: movement.clone(),
            junction_id: format!("junction{n}"),
            from_road_edge_id: entry.clone(),
            to_road_edge_id: exit.clone(),
        });
        traffic.maneuver_paths.push(ManeuverPath {
            id: path,
            movement_id: movement,
            entry_edge_id: entry,
            internal_edge_ids: vec![a, b],
            exit_edge_id: exit,
        });
    }
    add_lane("fixed", 2., 0.2, 3.);
    let curves = spatial
        .iter()
        .map(|edge| (edge.traffic_edge_id.as_str(), edge))
        .collect();
    let geometry = EdgeGeometry {
        mapping_neighbors: None,
        full_traffic: &traffic,
        requests: None,
        enable_shape: true,
        curves: &curves,
        regeneration: None,
        approaches: &HashSet::new(),
        internal_lanes: &HashSet::new(),
        clamps: &geom::BoundaryClamps::default(),
        keys: &HashMap::new(),
        arrival_programs: None,
        pinned_layout: false,
        direction: GeometryDirectionProfile::Compact5Deg,
    };
    let optional: BTreeMap<_, _> = traffic
        .maneuver_paths
        .iter()
        .map(|path| {
            let [a, b] = path.internal_edge_ids.as_slice() else {
                unreachable!()
            };
            (b.as_str(), a.as_str())
        })
        .collect();
    let failed = optional
        .iter()
        .flat_map(|(&b, &a)| [a, b])
        .collect::<BTreeSet<_>>();
    let original = Component::seed("a0")
        .expand(&traffic, |id| failed.contains(id))
        .unwrap();
    assert_eq!(original.paths.len(), pair_count as usize);
    assert_eq!(original.failed, failed);
    let mut expected_edges = original.edges.clone();
    if usable.contains(&0) {
        expected_edges.insert("fixed");
    }
    let mut pools: Vec<_> = failed.iter().map(|&id| (id, vec![0])).collect();
    let mut budget = AssignmentBudget {
        used: 1,
        ..Default::default()
    };
    let mut checks = Vec::new();
    let selected = select_pairings(
        &mut pools,
        &BTreeMap::new(),
        failed.iter().map(|&id| (id, vec![1])).collect(),
        &optional,
        &mut budget,
        |changed| {
            let extended = shape::include_neighbors(&traffic, geometry, original.clone(), changed)?;
            checks.push((changed.len(), extended.failed != failed));
            Ok(extended)
        },
        |component, pools, followers, budget| {
            assert_eq!(component.failed, failed);
            assert_eq!(component.paths, original.paths);
            assert_eq!(component.edges, expected_edges);
            assert_eq!(followers.len(), usable.len());
            select_retained(pools, followers, budget, reject, |_| Ok(vec![1]))
        },
    )
    .unwrap();
    assert_eq!(budget.used, 2);
    for n in 0..pair_count {
        let paired = u8::from(usable.contains(&n));
        assert_eq!(selected[&format!("a{n}")], paired);
        assert_eq!(selected[&format!("b{n}")], paired);
    }
    checks
}

#[test]
fn missing_pair_does_not_starve_usable_subsets() {
    for (pair_count, unavailable, max_checks) in [(136, 127, 20), (255, 253, 20), (255, 254, 2)] {
        assert_pair_remains_independent(pair_count, unavailable, max_checks);
    }
}

fn assert_pair_remains_independent(pair_count: usize, unavailable: usize, max_checks: usize) {
    let ids: Vec<_> = (0..pair_count * 2).map(|i| format!("lane{i:03}")).collect();
    let optional = ids
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| (pair[1].as_str(), pair[0].as_str()))
        .collect();
    let failed: BTreeSet<_> = ids.iter().map(String::as_str).collect();
    let missing = ids[2 * unavailable + 1].as_str();
    let mut pools: Vec<_> = failed.iter().map(|&id| (id, vec![0])).collect();
    let mut budget = AssignmentBudget {
        used: 1,
        ..Default::default()
    };
    let mut checks = Vec::new();
    let selected = select_pairings(
        &mut pools,
        &BTreeMap::new(),
        failed.iter().map(|&id| (id, vec![1])).collect(),
        &optional,
        &mut budget,
        |changed| {
            checks.push(changed.len());
            if changed.contains(missing) {
                return Err(missing_lane());
            }
            Ok(Component {
                failed: failed.clone(),
                ..Default::default()
            })
        },
        |_, pools, followers, budget| {
            assert_eq!(followers.len(), pair_count - 1);
            select_retained(pools, followers, budget, reject, |_| Ok(vec![1]))
        },
    )
    .unwrap();
    assert_eq!(checks[0], pair_count * 2);
    assert_eq!(checks[1], (pair_count - 1) * 2);
    assert!(
        checks.len() <= max_checks,
        "preflight count: {}",
        checks.len()
    );
    assert_eq!(budget.used, 2);
    for (i, id) in ids.iter().enumerate() {
        assert_eq!(selected[id], u8::from(i / 2 != unavailable));
    }
}

#[test]
fn pairing_subset_checks_are_bounded_even_when_none_can_compile() {
    let ids: Vec<_> = (0..18).map(|i| format!("edge{i:02}")).collect();
    let optional = ids
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| (p[1].as_str(), p[0].as_str()))
        .collect();
    let mut pools: Vec<_> = ids.iter().map(|id| (id.as_str(), vec![0])).collect();
    let mut budget = AssignmentBudget::default();
    let mut checks = 0;
    let mut attempts = 0;
    let error = select_pairings(
        &mut pools,
        &BTreeMap::new(),
        ids.iter().map(|id| (id.as_str(), vec![1])).collect(),
        &optional,
        &mut budget,
        |changed| {
            checks += 1;
            // 单对都可用，只有组合无法证明。此时仍必须保留检查上限。
            if changed.len() == 2 {
                Ok(Component {
                    failed: ids.iter().map(String::as_str).collect(),
                    ..Default::default()
                })
            } else {
                Err(missing_lane())
            }
        },
        |_, pools, followers, budget| {
            select_retained(pools, followers, budget, reject, |_| {
                attempts += 1;
                Err(failed("qualified assignment rejected"))
            })
        },
    )
    .unwrap_err();
    assert_eq!(checks, MAX_PAIRING_SUBSETS);
    assert!(attempts > 0);
    assert_eq!(budget.used, attempts);
    assert_eq!(kind(&error), ModelFault::PairingBudget);
}

#[test]
fn pairing_identity_and_verification_errors_do_not_try_another_subset() {
    let ids = ["a", "b", "c", "d"];
    for verify in [false, true] {
        let mut budget = AssignmentBudget::default();
        let mut checks = 0;
        let error = select_pairings(
            &mut ids.map(|id| (id, vec![0])),
            &BTreeMap::new(),
            ids.map(|id| (id, vec![1])).into(),
            &BTreeMap::from([("b", "a"), ("d", "c")]),
            &mut budget,
            |_| {
                checks += 1;
                if !verify {
                    return Err(mismatch(
                        CheckFault::RecoveryInputInconsistent,
                        "a",
                        "neighbor maneuver identity",
                    ));
                }
                Ok(Component {
                    failed: ids.into(),
                    ..Default::default()
                })
            },
            |_, pools, followers, budget| {
                let mut trial = true;
                select_retained(pools, followers, budget, reject, |_| {
                    if std::mem::take(&mut trial) {
                        Ok(vec![1])
                    } else {
                        Err(missing_lane())
                    }
                })
            },
        )
        .unwrap_err();
        assert_eq!(checks, 1);
        assert_eq!(budget.used, usize::from(verify));
        if verify {
            assert!(budget.stop == Stop::VerificationFailed);
            assert_eq!(
                error.check_fault(),
                Some((CheckFault::LocalNeighborMissing, vec![])),
                "{error}"
            );
        } else {
            assert_eq!(
                error.check_fault(),
                Some((CheckFault::RecoveryInputInconsistent, vec!["a"])),
                "{error}"
            );
        }
    }
}
