//! 同一进口和出口之间的两条机动。
use super::*;

fn alternatives(prefix: u32, suffix: u32) -> Junction {
    let mut j = shared_exit::alternatives();
    j.roads[0].internal_mm = prefix;
    j.roads[1].internal_mm = suffix;
    j
}

const SHORT: i64 = 8_500;
const LONG: i64 = 19_500;

fn check_branches(t: &Trial, prefix: u32, suffix: u32) {
    let w = audited(input(t, profiles(), 1)).unwrap();
    let root = w.revision();
    let traffic = root.traffic();
    let edges = [0, 1].map(|i| {
        t.paths()[i]
            .maneuver_edges()
            .iter()
            .map(|&id| root.identity().ordinal(id).unwrap())
            .collect::<Vec<_>>()
    });
    let a = &edges[0];
    let b = &edges[1];
    let start = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let end = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    assert_eq!(start, 1 + usize::from(prefix != 0));
    assert_eq!(end, 1 + usize::from(suffix != 0));
    let point = a[start - 1];
    assert_eq!(traffic.successors(point).unwrap().len(), 2);
    assert_eq!(traffic.predecessors(a[a.len() - end]).unwrap().len(), 2);
    assert_eq!(traffic.diverging_branches().branches(point).len(), 2);
    for i in [0, 1] {
        let p = &t.paths()[i];
        let offset = p.stations_mm[start];
        assert_eq!(offset, i64::from(prefix));
        let row = traffic
            .diverging_branches()
            .branches(point)
            .find(|r| {
                r.leader_branch()[0] == edges[i][start]
                    && r.follower_branch()[0] == edges[1 - i][start]
            })
            .unwrap();
        let d = i64::from(row.clearance_millimetres());
        assert_eq!(offset + d, p.exit_mm - i64::from(suffix));
        assert_eq!(p.clear_mm, p.exit_mm);
        eprintln!(
            "rejoin path={i} F={offset} D={d} E={} advance={}",
            p.exit_mm,
            row.projection_advance_millimetres()
        );
    }
}

#[test]
fn both_orders_use_the_actual_split_and_their_own_release_point() {
    for prefix in [0, 2_000] {
        for suffix in [0, 2_000] {
            for room in [SHORT, LONG] {
                let t = compile(&split::timed(alternatives(prefix, suffix), room));
                assert_ne!(t.paths()[0].exit_mm, t.paths()[1].exit_mm);
                for p in t.paths() {
                    assert_eq!(*p.stations_mm.last().unwrap() - p.clear_mm - LENGTH, room);
                }
                check_branches(&t, prefix, suffix);
                for i in [0, 1] {
                    split::drive(&t, i, room, false);
                }
            }
        }
    }
}

fn second_turn(radius_mm: u32) -> Shape {
    Shape::Right {
        radius_mm,
        transition_mm: 4_000,
        straightening_mm: 0,
        verified_mm_s: 8_000,
    }
}

#[test]
fn both_borrowed_turns_still_need_separate_reservations() {
    let mut j = alternatives(2_000, 2_000);
    j.paths[1].shape = second_turn(16_000);
    let t = compile(&split::timed(j, LONG));
    assert!(t.paths().iter().all(|p| p.steering.is_some()));
    check_branches(&t, 2_000, 2_000);
    for i in [0, 1] {
        split::drive(&t, i, LONG, false);
    }
}

#[test]
fn the_other_turn_waits_for_the_last_passage_beyond_the_common_exit() {
    let mut cross = alternatives(2_000, 2_000);
    cross
        .roads
        .push(road(3, [-30_000, -30_000], Heading::North));
    cross.roads.push(road(4, [-30_000, 1_000], Heading::North));
    cross.paths.push(Movement {
        entry: 2,
        exit: 3,
        ..junction().paths[1]
    });
    let t = compile(&split::timed(cross, LONG));
    let common = t.zones().iter().find(|z| z.pair == [0, 1]).unwrap();
    for i in [0, 1] {
        let p = &t.paths()[i];
        assert_eq!(common.end[i], p.exit_mm);
        assert!(p.clear_mm > p.exit_mm);
        assert_eq!(*p.stations_mm.last().unwrap() - p.clear_mm - LENGTH, LONG);
        eprintln!("rejoin C={} E={}", p.clear_mm, p.exit_mm);
        split::drive(&t, i, LONG, false);
    }
}

#[test]
fn the_other_route_and_a_trimmed_exit_cannot_cut_in() {
    for (prefix, suffix) in [(0, 0), (2_000, 2_000)] {
        let j = alternatives(prefix, suffix);
        merge::check_exit_placements(&compile(&split::timed(j.clone(), SHORT)));
        merge::check_replacements(&compile(&split::timed(j, LONG)));
    }
}

#[test]
fn changing_the_signal_twice_keeps_the_earliest_deadline_after_rejoining() {
    for trim_first in [false, true] {
        let j = split::timed(alternatives(2_000, 2_000), LONG);
        long_exit::check_queued_switches(j, |t| merge::queued(t, 0, trim_first));
    }
}

#[test]
fn each_direction_still_needs_the_full_budget_and_capacity() {
    merge::check_budget(alternatives(2_000, 2_000));
}

#[test]
fn parking_on_the_common_entry_or_exit_invalidates_the_time_bound() {
    let j = split::timed(alternatives(2_000, 2_000), LONG);
    let t = compile(&j);
    let mut w = merge::queued(&t, 0, true);
    let mut entry = j.clone();
    let pool = parking::with_pool();
    entry.accesses = pool.accesses;
    entry.parking = pool.parking;
    for parked in [entry, split::parked_branch(&j, 1)] {
        let bad = compile(&parked);
        assert_eq!(bad.paths(), t.paths());
        assert_eq!(bad.zones(), t.zones());
        assert_eq!(bad.signal(), t.signal());
        split::audit_switch(&mut w, &t, &bad);
    }
}

#[test]
fn a_third_branch_or_approach_requires_separate_timing_evidence() {
    for (prefix, suffix) in [(0, 0), (2_000, 2_000)] {
        let base = alternatives(prefix, suffix);
        let t = compile(&split::timed(base.clone(), LONG));
        let mut w = merge::queued(&t, 1, false);
        let mut third = base.clone();
        third.paths.push(Movement {
            shape: second_turn(14_000),
            ..third.paths[0]
        });
        let mut outside = base;
        outside
            .roads
            .push(road(1, [6_000, -30_000], Heading::North));
        outside.paths.push(Movement {
            entry: 2,
            ..outside.paths[0]
        });
        for j in [third, outside] {
            let bad = compile(&split::timed(j, LONG));
            assert_eq!(bad.paths().len(), 3);
            assert!(bad.paths().iter().all(|p| p.clear_mm == p.exit_mm));
            split::reject_changed_conflicts(&mut w, &t, &bad);
        }
    }
}
