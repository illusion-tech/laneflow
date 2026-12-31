use super::*;

#[test]
fn connected_crossing_has_its_own_complete_source_and_a_single_network_proof() {
    let mut j = junction();
    j.pavement.min = [-300_000; 2];
    j.roads.truncate(2);
    j.roads.push(road(2, [-30_000, 3_500], Heading::West));
    for r in &mut j.roads[1..] {
        r.outside_mm = 80_000;
    }
    let straight = j.paths[1];
    j.paths[1] = Movement {
        exit: 2,
        ..j.paths[0]
    };
    for (i, z) in [0, 3_500].into_iter().enumerate() {
        let entry = j.roads.len();
        j.roads.extend([
            Road {
                junction: 2,
                outside_mm: 80_000,
                ..road(2, [-110_000, z], Heading::West)
            },
            Road {
                junction: 2,
                outside_mm: 80_000,
                ..road(3, [-170_000, z], Heading::West)
            },
        ]);
        j.paths.push(Movement {
            entry,
            exit: entry + 1,
            ..straight
        });
        j.connections.push(Connection { exit: 1 + i, entry });
    }
    j.accesses.push(Access {
        sides: vec![(2, 15_000, 70_000), (1, 15_000, 70_000)],
        trace: Rectangle {
            min: [-100_000, -100],
            max: [-45_000, 3_600],
        },
        parking: false,
    });
    j.corridor_crossing = Some(0);
    // 距 B 停止线 10 m 仍侵入下游扫过，在原几何上把横移末端向上游退 5 m。
    assert!(matches!(solve(&j), Err(Failure::Intrusion(2, _, 2_501))));
    for s in &mut j.accesses[0].sides {
        s.2 = 65_000;
    }
    j.accesses[0].trace.min[0] = -95_000;
    let old = solve(&j).unwrap();
    check_crossing_clearance(&j, &old);
    j.roads[6].speed_mm_s -= 100;
    let new = solve(&j).unwrap();
    let a = old.objects();
    let b = new.objects();
    assert_eq!(a.corridor.unwrap(), b.corridor.unwrap());
    assert_ne!(a.main, b.main);
    assert_ne!(a.artifacts[0], b.artifacts[0]);
    new.diff_from(&old).unwrap();
    replay(&j, b, &profile(), new.counts().work).unwrap();
    for corridor in [None, Some(a.main)] {
        assert!(matches!(
            replay(&j, TrialObjects { corridor, ..b }, &profile(), u64::MAX),
            Err(Failure::Stale)
        ));
    }
    j.crossing = j.corridor_crossing;
    assert!(matches!(solve(&j), Err(Failure::Missing(_))));
}

fn check_crossing_clearance(base: &Junction, old: &Trial) {
    let mut j = base.clone();
    let v = j.design.default_vehicle;
    let top =
        j.accesses[0].trace.max[1] + (v.front_mm.max(v.rear_mm) + v.width_mm.div_ceil(2)) as i32;
    j.obstacles.push(Rectangle {
        min: [-65_000, top + 1],
        max: [-64_000, top + 2],
    });
    let corrected = solve(&j).unwrap();
    let safe = j.clone();
    j.obstacles[0].min[1] -= 1;
    assert!(matches!(
        solve(&j),
        Err(Failure::CrossingClearance {
            access: 0,
            obstacle: Some(0)
        })
    ));
    assert!(replay(&j, old.objects(), &profile(), u64::MAX).is_err());
    let revised = verify(&[j.clone(), safe], &profile(), u64::MAX).unwrap();
    assert!(revised.counts().work > corrected.counts().work);
    assert_eq!(revised.objects().artifacts, corrected.objects().artifacts);
    j.obstacles.clear();
    j.pavement.max[1] = top;
    assert!(matches!(
        solve(&j),
        Err(Failure::CrossingClearance {
            access: 0,
            obstacle: None
        })
    ));
    j.pavement.max[1] += 1;
    solve(&j).unwrap();
}

#[test]
fn separate_controllers_own_their_local_groups_and_timing() {
    let mut j = adjacent();
    let mut s = signal();
    s.controllers.push(Controller {
        phases_ms: [13_000, 5_000, 20_000],
        offset_ms: 101,
    });
    s.path_groups = vec![(1, 0), (1, 1), (0, 0), (0, 1)];
    s.clearance.resize(4, s.clearance[0]);
    j.signal = Some(s.clone());
    let t = solve(&j).unwrap();
    assert!(matches!(t.verify_timing(), Err(Failure::Timing(0, 1))));
    s.controllers[1].offset_ms = 100;
    j.signal = Some(s.clone());
    let fresh = solve(&j).unwrap();
    fresh.verify_timing().unwrap();
    assert!(matches!(
        replay(&j, t.objects(), &profile(), u64::MAX),
        Err(Failure::Stale)
    ));
    for groups in [
        [(0, 0), (0, 1), (0, 0), (0, 1)],
        [(0, 0), (0, 1), (1, 1), (1, 1)],
        [(2, 0), (1, 0), (0, 0), (0, 1)],
    ] {
        s.path_groups = groups.to_vec();
        j.signal = Some(s.clone());
        assert!(matches!(solve(&j), Err(Failure::Missing(_))));
    }
}

fn adjacent() -> Junction {
    use Heading::*;
    let mut j = junction();
    j.pavement.min = [-250_000; 2];
    j.roads[1].outside_mm = 60_000;
    j.roads[1].reserve_mm = 0;
    let branch = |c, p, h| Road {
        junction: 2,
        ..road(c, p, h)
    };
    j.roads.extend([
        Road {
            outside_mm: 60_000,
            reserve_mm: 0,
            ..branch(2, [-90_000, 0], West)
        },
        branch(4, [-150_000, 0], West),
        branch(5, [-120_000, -30_000], North),
        branch(6, [-120_000, 30_000], North),
    ]);
    j.connections.push(Connection { exit: 1, entry: 4 });
    let straight = j.paths[1];
    j.paths.extend([
        Movement {
            entry: 4,
            exit: 5,
            ..straight
        },
        Movement {
            entry: 6,
            exit: 7,
            ..straight
        },
    ]);
    j
}

fn tight() -> Junction {
    let mut j = adjacent();
    for r in [2, 3] {
        j.roads[r].boundary_mm[0] = -50_000;
    }
    for r in [1, 4] {
        j.roads[r].outside_mm = 28_000;
    }
    j.roads[4].boundary_mm[0] = -58_000;
    j.design.default_vehicle.front_mm = 3_800;
    j.design.default_vehicle.length_mm = 4_499;
    for m in &mut j.paths {
        m.vehicle = j.design.default_vehicle;
    }
    j
}

#[test]
fn gate_distance_covers_the_last_passage_and_full_vehicle() {
    let j = tight();
    let t = solve(&j).unwrap();
    let p = &t.paths()[0];
    let distance = *p.stations_mm.last().unwrap();
    assert_eq!(distance - p.exit_mm, 28_000);
    assert_eq!(p.clear_mm - p.exit_mm, 23_501);
    assert_eq!(p.clear_mm + i64::from(p.max_length_mm), distance);

    // 同步缩短共用车道并移动下游门。重新编制，不能复用上次的清空点。
    let mut short = j.clone();
    short.roads[4].boundary_mm[0] += 1;
    for r in [1, 4] {
        short.roads[r].outside_mm -= 1;
    }
    assert!(matches!(
        solve(&short),
        Err(Failure::GateSpace([0, 2], [1, 4], 1))
    ));
    // 分别从两侧挪入 1 m。每侧单独调整都留足空间，一起调整应报告两端。
    let mut wide = j.clone();
    // 上游整体移动，交叉点到该出口的几何距离始终相同。
    for r in &mut wide.roads[..4] {
        r.boundary_mm[0] += 1_000;
    }
    wide.roads[4].boundary_mm[0] -= 999;
    for r in [1, 4] {
        wide.roads[r].outside_mm += 1_999;
    }
    let mut first = wide.clone();
    for r in &mut first.roads[..4] {
        r.boundary_mm[0] -= 1_000;
    }
    for r in [1, 4] {
        first.roads[r].outside_mm -= 1_000;
    }
    let mut second = wide.clone();
    second.roads[4].boundary_mm[0] += 1_000;
    for r in [1, 4] {
        second.roads[r].outside_mm -= 1_000;
    }
    let trials = [wide, first, second];
    for test in &trials {
        solve(test).unwrap();
    }
    let mut rounds = trials.to_vec();
    rounds.push(short);
    assert!(matches!(
        verify(&rounds, &profile(), u64::MAX),
        Err(Failure::GateSpace([0, 2], [1, 4], 1))
    ));
    rounds.push(j);
    let corrected = verify(&rounds, &profile(), u64::MAX).unwrap();
    assert_eq!(corrected.paths(), t.paths());
}
#[test]
fn adjacent_junctions_share_the_road_and_replay_both_owners() {
    let j = adjacent();
    let t = solve(&j).unwrap();
    let paths = t.paths();
    assert_eq!(
        paths[0].route_edges().last(),
        paths[2].route_edges().first()
    );
    assert_eq!(
        t.zones().iter().map(|z| z.pair).collect::<Vec<_>>(),
        [[0, 1], [2, 3]]
    );
    let again = replay(&j, t.objects(), &profile(), t.counts().work).unwrap();
    assert_eq!(again.paths(), paths);
    assert_eq!(again.pairs(), t.pairs());
    assert!(matches!(
        verify(&[j], &profile(), t.counts().work - 1),
        Err(Failure::Budget(..))
    ));
}

#[test]
fn readback_rejects_swapped_junctions_even_with_the_same_roads_and_paths() {
    let j = adjacent();
    let mut other = j.clone();
    for road in &mut other.roads {
        road.junction = 3 - road.junction;
    }
    let mut budget = Budget {
        limit: 20_000_000,
        counts: Counts::default(),
    };
    let layout = source::Layout::build(&j, curve::Surface::new(&j).unwrap(), &mut budget).unwrap();
    let limits = layout.profile(profile());
    let t = solve(&j).unwrap();
    let swapped = solve(&other).unwrap();
    assert_eq!(t.paths(), swapped.paths());
    assert_eq!(t.zones(), swapped.zones());
    let network = swapped.objects().artifacts[0];
    let (_, native) = readback::compile(&layout, &limits, &swapped.source, &mut budget).unwrap();
    readback::read(
        &other,
        &layout,
        network,
        &native,
        Some(&swapped.proof),
        &mut budget,
    )
    .unwrap();
    assert!(matches!(
        readback::read(&j, &layout, network, &native, Some(&t.proof), &mut budget),
        Err(Failure::Stale)
    ));
    assert!(matches!(
        replay(&j, swapped.objects(), &profile(), u64::MAX),
        Err(Failure::Stale)
    ));
}

#[test]
fn split_link_with_offset_reverse_connection_and_distinct_groups() {
    let mut j = adjacent();
    let east = |junction, x, outside_mm| Road {
        junction,
        outside_mm,
        ..road(2, [x, 15_000], Heading::East)
    };
    j.roads.extend([
        east(2, -84_000, 44_000),
        east(1, -40_000, 44_000),
        east(2, -150_000, 20_000),
        east(1, 30_000, 20_000),
    ]);
    j.connections.push(Connection { exit: 8, entry: 9 });
    let straight = j.paths[1];
    j.paths.extend([
        Movement {
            entry: 10,
            exit: 8,
            ..straight
        },
        Movement {
            entry: 9,
            exit: 11,
            ..straight
        },
    ]);
    j.signal = Some(Signal {
        path_groups: vec![(0, 0), (0, 1), (0, 1), (0, 0), (0, 1), (0, 0)],
        clearance: vec![],
        ..signal()
    });
    let t = solve(&j).unwrap();
    let a = &t.paths()[0];
    let b = &t.paths()[2];
    let tail = a.route_edges().len() - 3;
    assert_eq!(&a.route_edges()[tail..], &b.route_edges()[..3]);
    assert_eq!(&b.stations_mm[..4], [-60_000, -50_000, -6_000, 0]);
    assert_eq!(
        t.paths()[4].route_edges().last(),
        t.paths()[5].route_edges().first()
    );
    assert!(
        t.pairs()
            .iter()
            .any(|p| p.pair == [0, 2] && p.shared_lane && !p.following && p.contacts.is_none())
    );
    replay(&j, t.objects(), &profile(), t.counts().work).unwrap();
}

#[test]
fn downstream_zero_internal_uses_the_shared_edges_only_successor() {
    let mut j = adjacent();
    j.roads[4].internal_mm = 0;
    j.roads[5].boundary_mm = j.roads[4].boundary_mm;
    j.roads[5].internal_mm = 0;
    j.roads[5].outside_mm = 60_000;
    let t = solve(&j).unwrap();
    let b = t.paths()[2].maneuver_edges();
    assert_eq!(b.len(), 2);
    assert_eq!(t.paths()[0].route_edges().last(), b.first());
    assert_eq!(t.occurrence(b).unwrap(), 2);
}

#[test]
fn malformed_connections_and_cross_owner_movements_are_rejected() {
    let bad: [fn(&mut Junction); 9] = [
        |j| j.connections.clear(),
        |j| j.connections.push(j.connections[0]),
        |j| j.connections[0].entry = usize::MAX,
        |j| j.roads[4].heading = Heading::East,
        |j| j.roads[4].boundary_mm[1] += 1,
        |j| j.roads[4].speed_mm_s -= 1,
        |j| j.roads[4].outside_mm -= 1,
        |j| j.roads[4].corridor += 1,
        |j| j.roads[5].junction = 1,
    ];
    for change in bad {
        let mut j = adjacent();
        change(&mut j);
        assert!(matches!(solve(&j), Err(Failure::Topology(_))));
    }
    let mut j = adjacent();
    j.paths[2].vehicle.width_mm -= 1;
    assert!(matches!(solve(&j), Err(Failure::ConnectionCoverage(4))));
    let mut j = adjacent();
    j.accesses.push(Access {
        sides: vec![(1, 10_000, 12_000)],
        parking: true,
        trace: Rectangle {
            min: [-43_000, -1_000],
            max: [-39_000, 1_000],
        },
    });
    assert!(matches!(
        solve(&j),
        Err(Failure::Missing("连接车道上的设施尚未核对两端里程"))
    ));
    let mut j = adjacent();
    j.paths.push(j.paths[0]);
    assert!(matches!(solve(&j), Err(Failure::Topology(4))));
}

#[test]
fn second_round_rechecks_previously_disjoint_paths() {
    let j = adjacent();
    let t = solve(&j).unwrap();
    assert!(
        t.pairs()
            .iter()
            .any(|p| p.pair == [0, 3] && p.separation_um.is_some())
    );
    let mut changed = j.clone();
    for r in [6, 7] {
        changed.roads[r].boundary_mm[0] = -7_000;
    }
    assert!(matches!(
        verify(&[j, changed], &profile(), u64::MAX),
        Err(Failure::CrossJunction([0, 3], _))
    ));
}
