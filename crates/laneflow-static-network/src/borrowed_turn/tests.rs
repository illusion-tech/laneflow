use super::*;
use laneflow_static_contract::{ExactByteLength, NetworkRevisionId, Sha256Digest};

mod fixture;

const STEERING: BorrowedSteering = BorrowedSteering {
    minimum_rear_radius_m: 0.0,
    maximum_curvature_rate_per_m2: 0.0,
    verified_speed_mm_s: 10_000,
};

// 模拟受信工具。签发只存在于本测试模块，不给 production 或共享测试 feature 留入口。
fn issue(root: &SharedNetworkRevision, bytes: &[u8], count: u32) -> CheckedBorrowedTurns {
    let traffic = root.traffic();
    let relations = traffic.relations();
    let conflict = root.conflict();
    let mut turns = vec![];
    let mut geometry = vec![];
    let mut pairs = vec![];
    let mut contacts = vec![];
    for raw in 0..count {
        let path = Path::from_raw(raw);
        let view = traffic.maneuvers().maneuver_path(path).unwrap();
        let junction = relations.movement_junction(view.movement()).unwrap();
        let conditions = BorrowedSteering::decode(1, Some(0.), Some(0.), Some(10_000), Some(1))
            .unwrap()
            .unwrap();
        turns.push((path, conditions));
        geometry.push(Geometry {
            progress_ratio_ppm: vec![1_000_000; 3].into(),
            steering_from_mm: 30_000,
            unwind_at_mm: 70_000 + u64::from(traffic.vehicle_minimums().rear_mm),
            upstream: Box::default(),
            downstream: Box::new([Continuation {
                edge: traffic.successors(view.edges()[2]).unwrap()[0],
                remaining_mm: 2_000,
                progress_ratio_ppm: 1_000_000,
            }]),
        });
        for &movement in relations.junction_movements(junction).unwrap() {
            for &other in relations.movement_paths(movement).unwrap() {
                pairs.push(Pair {
                    paths: [path, other],
                    coverage: [path, other].map(|p| {
                        traffic
                            .path_design(p)
                            .unwrap()
                            .coverage(traffic.vehicle_minimums(), PassageOrigin::Tool)
                    }),
                    separation_um: [1_000; 2],
                    following_gap_mm: if path == other { [1; 2] } else { [0; 2] },
                });
            }
        }
        for &stream in conflict.maneuver_path_participant_streams(path).unwrap() {
            let &passage = conflict
                .participant_stream(stream)
                .unwrap()
                .passages()
                .first()
                .unwrap();
            let zone = passage.conflict_zone();
            for &other in conflict.conflict_zone(zone).unwrap().participant_streams() {
                contacts.push(Contact {
                    zone,
                    streams: [stream, other],
                    coverage: [passage.coverage(); 2],
                    bounds: (stream != other).then_some(
                        [Bounds {
                            head_lower_um: 30_000_001,
                            tail_upper_um: 69_999_999,
                        }; 2],
                    ),
                });
            }
        }
    }
    let mut checked = CheckedBorrowedTurns {
        origin: *root.canonical_origin(),
        turns: turns.into(),
        records: Records {
            tool_version: fixture::TOOL.into(),
            rule_version: 1,
            source_digest: Sha256::digest(bytes).into(),
            geometry: geometry.into(),
            pairs: pairs.into(),
            contacts: contacts.into(),
            work_limit: 10_000,
        },
        binding: [0; 32],
    };
    checked.binding = checked.replay(root).unwrap();
    checked
}

fn sample() -> (SharedNetworkRevision, CheckedBorrowedTurns) {
    let source = fixture::source(10.);
    let root = fixture::replay(source.as_bytes());
    let proof = issue(&root, source.as_bytes(), 1);
    assert_eq!(proof.records.pairs.len(), 3);
    assert_eq!(proof.records.contacts.len(), 2);
    (root, proof)
}

#[test]
fn replay_the_editing_source_and_check_the_exact_published_identity() {
    let source = fixture::source(10.);
    let first = fixture::replay(source.as_bytes());
    let proof = issue(&first, source.as_bytes(), 3);
    let mut root = fixture::replay(source.as_bytes());
    assert_eq!(proof.turns().len(), 3);
    assert_eq!(proof.origin(), *root.canonical_origin());
    assert_ne!(proof.binding(), [0; 32]);
    assert_eq!(proof.records.pairs.len(), 9);
    assert_eq!(proof.records.contacts.len(), 4);
    proof.revalidate(&root).unwrap();
    let origin = proof.origin();
    let digest = origin.canonical_artifact_digest();
    let length = origin.canonical_artifact_byte_length();
    let revision = origin.network_revision();
    let other = Sha256Digest::from_bytes([7; 32]);
    for (hash, size, id) in [
        (other, length, revision),
        (digest, ExactByteLength::new(length.get() - 1), revision),
        (digest, length, NetworkRevisionId::from_digest(other)),
    ] {
        root.origin =
            CanonicalNetworkOrigin::new(hash, size, id, origin.static_contract_versions());
        assert_eq!(proof.revalidate(&root), Err(Error::Origin));
    }
    let changed = fixture::replay(fixture::source(9.).as_bytes());
    assert_eq!(proof.revalidate(&changed), Err(Error::Origin));
}

#[test]
fn invalid_or_stale_records_do_not_become_trusted_by_readback() {
    let (root, mut proof) = sample();
    proof.revalidate(&root).unwrap();
    proof.records.rule_version += 1;
    assert_eq!(proof.revalidate(&root), Err(Error::Source));
    proof.records.rule_version -= 1;
    proof.records.source_digest[0] ^= 1;
    assert_eq!(proof.revalidate(&root), Err(Error::Source));
    proof.records.source_digest[0] ^= 1;
    proof.records.tool_version = "unverified".into();
    assert_eq!(proof.revalidate(&root), Err(Error::Source));
    proof.records.tool_version = fixture::TOOL.into();
    let path = proof.turns[0].0;
    proof.turns[0].1.verified_speed_mm_s += 1;
    assert_eq!(proof.revalidate(&root), Err(Error::Source));
    proof.turns[0].1.minimum_rear_radius_m = f64::INFINITY;
    assert_eq!(proof.revalidate(&root), Err(Error::Path(path)));
    proof.turns[0].1 = STEERING;
    proof.records.geometry[0].unwind_at_mm += 1;
    let limit = 70_000 + u64::from(root.traffic().vehicle_minimums().rear_mm);
    assert_eq!(
        proof.revalidate(&root),
        Err(Error::Unwind(path, limit + 1, limit))
    );
    proof.records.geometry[0].unwind_at_mm -= 1;
    proof.records.geometry[0].progress_ratio_ppm[2] += 1;
    let exit = root
        .traffic()
        .maneuvers()
        .maneuver_path(path)
        .unwrap()
        .edges()[2];
    assert_eq!(
        proof.revalidate(&root),
        Err(Error::Speed(path, exit, 10_001, 10_000))
    );
    proof.records.geometry[0].progress_ratio_ppm[2] -= 1;
    proof.revalidate(&root).unwrap();
    proof.records.work_limit = 1;
    assert_eq!(proof.revalidate(&root), Err(Error::Budget));
}

#[test]
fn missing_pair_including_unprotected_and_following_cases_fails() {
    let (root, mut proof) = sample();
    let own = proof.turns[0].0;
    let omitted = proof
        .records
        .pairs
        .iter()
        .position(|p| {
            root.conflict()
                .maneuver_path_participant_streams(p.paths[1])
                .unwrap()
                .is_empty()
        })
        .unwrap();
    let other = proof.records.pairs[omitted].paths[1];
    let same = proof
        .records
        .pairs
        .iter_mut()
        .find(|p| p.paths[1] == own)
        .unwrap();
    same.following_gap_mm[1] = 2;
    assert_eq!(proof.revalidate(&root), Err(Error::Pair(own, own)));
    let same = proof
        .records
        .pairs
        .iter_mut()
        .find(|p| p.paths[1] == own)
        .unwrap();
    same.following_gap_mm[1] = 1;
    proof.records.pairs[omitted].following_gap_mm[1] = 1;
    assert_eq!(proof.revalidate(&root), Err(Error::Pair(own, other)));
    proof.records.pairs[omitted].following_gap_mm[1] = 0;
    proof.records.pairs[omitted].coverage[1].width_mm -= 1;
    assert_eq!(proof.revalidate(&root), Err(Error::Pair(own, other)));
    proof.records.pairs[omitted].coverage[1].width_mm += 1;
    proof.records.pairs[omitted].separation_um[1] = 0;
    assert_eq!(proof.revalidate(&root), Err(Error::Pair(own, other)));
    proof.records.pairs[omitted].separation_um[1] = 1_000;
    proof.revalidate(&root).unwrap();
    let mut pairs = proof.records.pairs.into_vec();
    pairs.remove(omitted);
    proof.records.pairs = pairs.into();
    assert_eq!(proof.revalidate(&root), Err(Error::Pair(own, other)));
}

#[test]
fn both_sides_must_be_proved_for_their_full_range_and_interval() {
    let (mut root, mut proof) = sample();
    let index = proof
        .records
        .contacts
        .iter()
        .position(|p| p.streams[0] != p.streams[1])
        .unwrap();
    let zone = proof.records.contacts[index].zone;
    for side in 0..2 {
        let stream = proof.records.contacts[index].streams[side];
        let p = root.conflict.stream_passage_ranges[stream.index()].start() as usize;
        let original = root.conflict.passages[p];
        root.conflict.passages[p].coverage.origin = PassageOrigin::Author;
        assert_eq!(proof.revalidate(&root), Err(Error::Coverage(stream, zone)));
        root.conflict.passages[p] = original;
        root.conflict.passages[p].coverage.width_mm -= 1;
        assert!(
            matches!(proof.revalidate(&root), Err(Error::Range(_,detail)) if detail.actual_mm == detail.bound_mm + 1)
        );
        root.conflict.passages[p] = original;
        proof.records.contacts[index].coverage[side].rear_mm[1] -= 1;
        assert_eq!(proof.revalidate(&root), Err(Error::Coverage(stream, zone)));
        proof.records.contacts[index].coverage[side].rear_mm[1] += 1;
        let bounds = proof.records.contacts[index].bounds.unwrap();
        proof.records.contacts[index].bounds.as_mut().unwrap()[side].head_lower_um -= 1;
        assert_eq!(proof.revalidate(&root), Err(Error::Interval(stream, zone)));
        proof.records.contacts[index].bounds = Some(bounds);
        proof.records.contacts[index].bounds.as_mut().unwrap()[side].tail_upper_um += 1;
        assert_eq!(proof.revalidate(&root), Err(Error::Interval(stream, zone)));
        proof.records.contacts[index].bounds = Some(bounds);
        root.conflict.passages[p].entry = crate::ConflictPathAnchor::Interior {
            path_edge_index: 1,
            progress_millimetres: 1,
        };
        assert_eq!(proof.revalidate(&root), Err(Error::Interval(stream, zone)));
        root.conflict.passages[p].entry = original.exit;
        assert_eq!(proof.revalidate(&root), Err(Error::Interval(stream, zone)));
        root.conflict.passages[p] = original;
        root.conflict.passages[p].admission_gate = root.conflict.passages[1 - p].admission_gate;
        assert_eq!(proof.revalidate(&root), Err(Error::Interval(stream, zone)));
        root.conflict.passages[p] = original;
    }
    proof.revalidate(&root).unwrap();
    proof.records.contacts = Box::default();
    assert!(matches!(proof.revalidate(&root), Err(Error::Coverage(..))));
}

#[test]
fn same_path_cannot_rely_on_a_reservation_at_either_clearance_or_outlet() {
    let (mut root, mut proof) = sample();
    let index = proof
        .records
        .contacts
        .iter()
        .position(|p| p.streams[0] == p.streams[1])
        .unwrap();
    let contact = &proof.records.contacts[index];
    let stream = contact.streams[0];
    let zone = contact.zone;
    let p = root.conflict.stream_passage_ranges[stream.index()].start() as usize;
    for (exit, limit_um) in [
        (
            crate::ConflictPathAnchor::Interior {
                path_edge_index: 1,
                progress_millimetres: 35_000,
            },
            65_000_000,
        ),
        (crate::ConflictPathAnchor::EdgeBoundary(3), 70_000_000),
    ] {
        root.conflict.passages[p].exit = exit;
        // 同时调整另一对的保守上界，使其仍在这段保护内。
        for contact in &mut proof.records.contacts {
            contact.bounds = Some(
                [Bounds {
                    head_lower_um: 30_000_001,
                    tail_upper_um: limit_um - 1,
                }; 2],
            );
        }
        proof.replay(&root).unwrap();
        proof.records.contacts[index].bounds.as_mut().unwrap()[0].tail_upper_um = limit_um;
        assert_eq!(proof.replay(&root), Err(Error::Interval(stream, zone)));
    }
}

#[test]
fn world_speed_margin_covers_the_whole_crossing_tick_before_ratio_rounding() {
    let (root, mut proof) = sample();
    let path = proof.turns[0].0;
    let middle = root.traffic.maneuvers.maneuver_path(path).unwrap().edges()[1];
    // 进口限速 11000，最早受限位置在下游 1 mm。模拟非零转向条件，
    // 用同一套隔离签发和重放核对 100 ms 内最多 400 mm/s 的速度变化。
    proof.turns[0].1 = BorrowedSteering {
        minimum_rear_radius_m: 100.,
        maximum_curvature_rate_per_m2: 0.0001,
        verified_speed_mm_s: 10_000,
    };
    proof.binding = proof.replay(&root).unwrap();
    proof.revalidate(&root).unwrap();
    assert_eq!(
        proof.revalidate_with_speed_margin(&root, |_, _| 400),
        Err(Error::Speed(path, middle, 10_400, 10_000))
    );
    proof.turns[0].1.verified_speed_mm_s = 10_400;
    proof.binding = proof.replay(&root).unwrap();
    proof
        .revalidate_with_speed_margin(&root, |_, _| 400)
        .unwrap();
    proof.records.geometry[0].progress_ratio_ppm[1] = 1_000_001;
    proof.binding = proof.replay(&root).unwrap();
    assert_eq!(
        proof.revalidate_with_speed_margin(&root, |_, _| 400),
        Err(Error::Speed(path, middle, 10_401, 10_400))
    );
}

#[test]
fn only_the_tool_bound_and_vehicle_range_determine_which_speed_limits_apply() {
    let (mut root, mut proof) = sample();
    let path = proof.turns[0].0;
    let entry = root.traffic.maneuvers.maneuver_path(path).unwrap().edges()[0];
    let incoming = root.traffic.predecessors(entry).unwrap()[0];
    let outgoing = proof.records.geometry[0].downstream[0].edge;
    let missing = Err(Error::Geometry(path));
    // 最早受限前杠在 30001 mm，进口末端为 30000 mm，只有进口可以较快。
    assert_eq!(
        root.traffic.lane_speed_limits_millimetres_per_second[entry.index()],
        11_000
    );
    proof.revalidate(&root).unwrap();
    // 恰在接缝，两条边都要核对。
    proof.records.geometry[0].steering_from_mm -= 1;
    assert_eq!(
        proof.replay(&root),
        Err(Error::Speed(path, entry, 11_000, 10_000))
    );
    root.traffic.lane_speed_limits_millimetres_per_second[entry.index()] = 10_000;
    proof.records.geometry[0].steering_from_mm = -2;
    assert_eq!(proof.replay(&root), missing);
    proof.records.geometry[0].upstream = Box::new([Continuation {
        edge: incoming,
        remaining_mm: 1,
        progress_ratio_ppm: 1_000_000,
    }]);
    proof.replay(&root).unwrap();
    root.traffic.lane_speed_limits_millimetres_per_second[incoming.index()] = 10_001;
    assert_eq!(
        proof.replay(&root),
        Err(Error::Speed(path, incoming, 10_001, 10_000))
    );
    root.traffic.lane_speed_limits_millimetres_per_second[incoming.index()] = 10_000;
    root.traffic.lane_speed_limits_millimetres_per_second[outgoing.index()] = 10_001;
    assert_eq!(
        proof.replay(&root),
        Err(Error::Speed(path, outgoing, 10_001, 10_000))
    );
    proof.records.geometry[0].downstream[0].remaining_mm -= 1;
    assert_eq!(proof.replay(&root), missing);
    proof.records.geometry[0].downstream = Box::default();
    assert_eq!(proof.replay(&root), missing);
}

#[test]
fn path_owner_gate_and_geometry_are_not_optional() {
    let (mut root, proof) = sample();
    let path = proof.turns[0].0;
    let gate = root
        .traffic
        .maneuvers
        .maneuver_path(path)
        .unwrap()
        .maneuver_gates()[0];
    root.traffic.relations.gate_transition_index[gate.index()] = 1;
    assert_eq!(proof.revalidate(&root), Err(Error::Gate(path)));
    root.traffic.relations.gate_transition_index[gate.index()] = 0;
    root.traffic.relations.gate_path[gate.index()] = Path::from_raw(1);
    assert_eq!(proof.revalidate(&root), Err(Error::Gate(path)));
    root.traffic.relations.gate_path[gate.index()] = path;
    root.traffic.maneuvers.maneuver_gate_ranges[path.index()] = crate::RangeU32::new(0, 2);
    assert_eq!(proof.revalidate(&root), Err(Error::Gate(path)));
    root.traffic.maneuvers.maneuver_gate_ranges[path.index()] = crate::RangeU32::new(0, 1);
    proof.revalidate(&root).unwrap();
    root.spatial = None;
    assert_eq!(proof.revalidate(&root), Err(Error::Geometry(path)));
}
