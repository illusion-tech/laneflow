use super::*;

fn vehicle(index: u32) -> VehicleHandle {
    VehicleHandle::new(index, 0)
}
fn route(index: u32) -> RouteHandle {
    RouteHandle::new(index, 0)
}
fn address(zone: u32, stream: u32, passage: u32) -> ConflictPassageAddress {
    ConflictPassageAddress::new(
        ConflictZoneOrdinal::from_raw(zone),
        ParticipantStreamOrdinal::from_raw(stream),
        passage,
    )
}

#[test]
fn cell_lookup_preserves_canonical_slots_and_rejects_wrong_addresses() {
    // 同一流的路线局部顺序不同于 zone 顺序，且相邻流有相同 zone。
    let input = vec![
        address(3, 0, 0),
        address(1, 0, 1),
        address(2, 1, 0),
        address(0, 1, 1),
        address(4, 1, 2),
        address(0, 2, 0),
    ];
    let mut expected = input.clone();
    expected.sort_unstable();
    let arbiter = ConflictArbiter::new(input, 3).expect("arbiter");
    assert_eq!(&*arbiter.derived.addresses, expected.as_slice());
    for zone in 0..6 {
        for stream in 0..4 {
            for local in 0..4 {
                let query = address(zone, stream, local);
                assert_eq!(
                    arbiter.read().cell_index(query).ok(),
                    expected.binary_search(&query).ok(),
                    "{query:?}"
                );
            }
        }
    }
    for query in [
        address(u32::MAX, 0, 0),
        address(0, u32::MAX, 0),
        address(0, 0, u32::MAX),
    ] {
        assert_eq!(
            arbiter.read().cell_index(query),
            Err(ConflictAcquireError::InvalidBundle)
        );
    }
    assert_eq!(&*arbiter.derived.cell_lookup.stream_offsets, &[0, 2, 5, 6]);
    let lookup_bytes = 4 * (3 + 1 + 6);
    assert_eq!(
        arbiter.derived.cell_lookup.retained_logical_bytes(),
        lookup_bytes
    );
    // zone 下标 0..=4 的首 cell 表。
    assert_eq!(&*arbiter.derived.zone_heads, &[0, 2, 3, 4, 5]);
    assert_eq!(
        arbiter.derived.retained_logical_bytes(),
        retained_slice_bytes(&arbiter.derived.addresses) + lookup_bytes + 4 * 5
    );
}

#[test]
fn cell_lookup_empty_root_keeps_no_backing() {
    let arbiter = ConflictArbiter::new(Vec::new(), 0).expect("empty arbiter");
    assert_eq!(arbiter.derived.retained_logical_bytes(), 0);
    assert_eq!(
        arbiter.read().cell_index(address(0, 0, 0)),
        Err(ConflictAcquireError::InvalidBundle)
    );
}

#[test]
fn cell_lookup_rejects_incomplete_local_rows_before_publication() {
    for input in [
        vec![address(0, 0, 1)],
        vec![address(0, 0, 0), address(1, 0, 0)],
        vec![address(0, u32::MAX, 0)],
    ] {
        assert!(matches!(
            ConflictCellLookup::build(&input, 1),
            Err(ConflictInstallError::InvalidNetwork) | Err(ConflictInstallError::CapacityOverflow)
        ));
    }
    assert!(matches!(
        ConflictCellLookup::build(&[], usize::MAX),
        Err(ConflictInstallError::CapacityOverflow)
    ));
    assert!(matches!(
        ConflictCellLookup::build(&[], 1),
        Err(ConflictInstallError::InvalidNetwork)
    ));
}

#[test]
fn cell_lookup_allocation_failure_can_retry() {
    let addresses = [address(1, 0, 0), address(2, 1, 0)];
    for remaining in 0..2 {
        set_allocation_failpoint(Some(remaining));
        let failed = ConflictCellLookup::build(&addresses, 2);
        set_allocation_failpoint(None);
        assert!(matches!(
            failed,
            Err(ConflictInstallError::AllocationFailed)
        ));
        let retry = ConflictCellLookup::build(&addresses, 2).expect("retry");
        for (slot, address) in addresses.iter().enumerate() {
            assert_eq!(retry.get(&addresses, *address), Some(slot));
        }
    }
}

fn stable_locator(zone: u8, stream: u8) -> ConflictPassageLocator {
    ConflictPassageLocator::new(
        ParticipantStreamId::from_untyped(laneflow_static_contract::StableId128::from_bytes(
            [stream; 16],
        )),
        ConflictZoneId::from_untyped(laneflow_static_contract::StableId128::from_bytes(
            [zone; 16],
        )),
    )
}
fn passage_range(
    route_index: u32,
    maneuver: u32,
    gate_hop: u32,
    first_occurrence: u32,
    count: u32,
) -> ConflictPassageRange {
    ConflictPassageRange::new(
        route(route_index),
        maneuver,
        gate_hop,
        first_occurrence,
        count,
    )
    .unwrap()
}
fn clearing_state(owner: VehicleHandle, reservation: ConflictReservation) -> crate::VehicleState {
    crate::VehicleState {
        handle: owner,
        profile: laneflow_static_contract::VehicleProfileOrdinal::from_raw(0),
        class: laneflow_static_contract::ParticipantClassOrdinal::from_raw(0),
        route: reservation.route(),
        route_edge_index: 0,
        progress_mm: 0,
        carry_um: 0,
        speed_mm_s: 0,
        length_mm: 4_000,
        status: crate::VehicleStatus::Active,
        maneuver_traversal: Some(crate::ManeuverTraversalState {
            route: reservation.route(),
            maneuver_occurrence_index: reservation.maneuver_occurrence_index(),
            phase: crate::ManeuverTraversalPhase::Clearing {
                admission_gate_hop: reservation.admission_gate_hop(),
            },
        }),
        waiting_membership: None,
    }
}
fn downstream_claims(
    route_edges: &[LaneEdgeOrdinal],
    edge_lengths_mm: &[u32],
    gate_crossed_side: DownstreamRoutePoint,
    farthest_clearance: DownstreamRoutePoint,
    vehicle_length_mm: u32,
    storage_upper_bound: DownstreamRoutePoint,
) -> Result<Vec<DownstreamInterval>, ConflictAcquireError> {
    let mut claims = Vec::new();
    prove_downstream_clearance(
        route_edges,
        edge_lengths_mm,
        gate_crossed_side,
        farthest_clearance,
        vehicle_length_mm,
        storage_upper_bound,
        &mut claims,
    )?;
    Ok(claims)
}

#[test]
fn sparse_frontier_clear_resets_every_written_cell() {
    let addresses: Vec<_> = (0..64).map(|index| address(index, index, 0)).collect();
    let mut arbiter = ConflictArbiter::new(addresses.clone(), 8).unwrap();
    let cleared = || vec![ApproachFrontierCell::default(); addresses.len()];
    for overflow in [false, true] {
        for (round, cell) in [3_usize, 17, 17, 40, 63].into_iter().enumerate() {
            arbiter
                .insert_approach_owner_reduced(
                    addresses[cell],
                    vehicle(round as u32),
                    round as u32,
                    ApproachEstimate::Finite(round as u64),
                )
                .unwrap();
        }
        // 溢出时登记表不再可信，须退回全表清空。
        arbiter.workspace.frontier_dirty_overflow = overflow;
        if overflow {
            arbiter.workspace.frontier_dirty.clear();
        }
        assert_ne!(arbiter.read().approach_frontier_cells(), cleared());
        arbiter.clear_approach_frontier();
        assert_eq!(arbiter.read().approach_frontier_cells(), cleared());
        assert!(arbiter.workspace.frontier_dirty.is_empty());
        assert!(!arbiter.workspace.frontier_dirty_overflow);
    }
}

#[test]
fn packed_candidate_keys_order_like_full_keys() {
    let kinds = [
        GateCandidateKind::Protected,
        GateCandidateKind::Permissive,
        GateCandidateKind::Uncontrolled,
    ];
    let priorities = [
        None,
        Some(i32::MIN),
        Some(-1),
        Some(0),
        Some(1),
        Some(i32::MAX),
    ];
    let ticks = [0, 1, u64::MAX];
    let waiting = [None, Some(0), Some(7), Some(u64::MAX)];
    let sequences = [0, 3, u32::MAX];
    let mut keys = Vec::new();
    for kind in kinds {
        for priority in priorities {
            for tick in ticks {
                for admission in waiting {
                    for sequence in sequences {
                        for tail in [0, u32::MAX] {
                            keys.push((
                                ConflictCandidateOrderKey::new(
                                    kind, priority, tick, admission, sequence,
                                ),
                                tail,
                            ));
                        }
                    }
                }
            }
        }
    }
    for left in &keys {
        for right in &keys {
            assert_eq!(
                left.0.packed(left.1).cmp(&right.0.packed(right.1)),
                left.cmp(right),
                "{left:?} {right:?}"
            );
        }
    }
}

#[test]
fn zone_heads_match_full_zone_search() {
    // zone 的 cell 数取 1..=17；每 5 个 zone 空一个，覆盖无 cell 的 zone 与末尾之后的 zone。
    let mut addresses = Vec::new();
    for zone in (0..40_u32).filter(|zone| zone % 5 != 3) {
        for _ in 0..(zone * 7 % 17 + 1) {
            let stream = addresses.len() as u32;
            addresses.push(address(zone, stream, 0));
        }
    }
    let arbiter = ConflictArbiter::new(addresses.clone(), 1).unwrap();
    let read = arbiter.read();
    for zone in 0..45_u32 {
        let zone = ConflictZoneOrdinal::from_raw(zone);
        assert_eq!(
            read.zone_index(zone),
            addresses.partition_point(|address| address.zone() < zone),
            "{zone:?}"
        );
    }
    for (cell, address) in addresses.iter().enumerate() {
        assert_eq!(
            read.zone_head(cell),
            addresses.partition_point(|other| other.zone() < address.zone()),
            "{cell}"
        );
    }
}

/// 整体校验与按 1..=4 段切开的分段校验都须得到 `expected`。
fn assert_authority(
    arbiter: &ConflictArbiter,
    owner_valid: impl Fn(VehicleHandle) -> bool + Copy,
    expected: bool,
) {
    assert_eq!(arbiter.authority_owners_valid(owner_valid, 100), expected);
    for parts in 1..=4 {
        assert_eq!(
            arbiter.authority_valid_in_parts(owner_valid, 100, parts),
            expected,
            "{parts} parts"
        );
    }
}

#[test]
fn cleared_reservation_cells_require_actual_clear_history() {
    let owner = vehicle(1);
    let cleared = address(0, 0, 0);
    let occupied = address(1, 0, 1);
    let mut arbiter = ConflictArbiter::new(vec![cleared, occupied], 2).expect("arbiter");
    let downstream =
        [DownstreamInterval::new(LaneEdgeOrdinal::from_raw(0), 0, 10).expect("downstream")];
    arbiter
        .restore_reservation(
            owner,
            RestoredConflictReservation {
                follower_gap_mm: 5,
                acquired_tick: 10,
                downstream_target: DownstreamRoutePoint::new(0, 10, 0).unwrap(),
                passage_range: passage_range(0, 0, 0, 0, 2),
                cells: &[
                    RestoredConflictCell {
                        address: cleared,
                        occupant: false,
                        cleared: true,
                    },
                    RestoredConflictCell {
                        address: occupied,
                        occupant: true,
                        cleared: false,
                    },
                ],
                downstream: &downstream,
                duties: &[],
            },
        )
        .expect("restore reservation");
    assert_authority(&arbiter, |candidate| candidate == owner, false);

    arbiter
        .restore_lag_reference(cleared, ConflictLagReference::ActualClear(999))
        .expect("restore old actual clear");
    assert_authority(&arbiter, |candidate| candidate == owner, false);

    arbiter
        .restore_lag_reference(cleared, ConflictLagReference::ActualClear(1_000))
        .expect("restore acquisition-time clear");
    assert_authority(&arbiter, |candidate| candidate == owner, true);

    arbiter
        .restore_lag_reference(cleared, ConflictLagReference::CutoverFloor(0))
        .expect("replace with cutover floor");
    assert_authority(&arbiter, |candidate| candidate == owner, false);
}

#[test]
fn migration_rows_cover_lazy_cells_once_in_canonical_order() {
    let first = address(0, 0, 0);
    let second = address(1, 0, 1);
    let arbiter = ConflictArbiter::new(vec![second, first], 1).expect("arbiter");
    assert_eq!(
        arbiter.migration_rows().collect::<Vec<_>>(),
        vec![
            (first, ConflictLagReference::NoHistory, false),
            (second, ConflictLagReference::NoHistory, false),
        ]
    );
}

#[test]
fn persistence_view_indexes_each_reservation_without_rescanning_claims() {
    let first_owner = vehicle(1);
    let second_owner = vehicle(3);
    let first_cell = address(0, 0, 0);
    let second_cell = address(1, 0, 1);
    let first_claims = [
        DownstreamInterval::new(LaneEdgeOrdinal::from_raw(0), 0, 10).expect("claim"),
        DownstreamInterval::new(LaneEdgeOrdinal::from_raw(1), 0, 10).expect("claim"),
    ];
    let second_claims =
        [DownstreamInterval::new(LaneEdgeOrdinal::from_raw(2), 0, 10).expect("claim")];
    let mut arbiter = ConflictArbiter::new(vec![first_cell, second_cell], 4).expect("arbiter");
    let first = arbiter
        .restore_reservation(
            first_owner,
            RestoredConflictReservation {
                follower_gap_mm: 5,
                acquired_tick: 1,
                downstream_target: DownstreamRoutePoint::new(1, 10, 0).unwrap(),
                passage_range: passage_range(0, 0, 0, 0, 1),
                cells: &[RestoredConflictCell {
                    address: first_cell,
                    occupant: true,
                    cleared: false,
                }],
                downstream: &first_claims,
                duties: &[],
            },
        )
        .expect("first reservation");
    let second = arbiter
        .restore_reservation(
            second_owner,
            RestoredConflictReservation {
                follower_gap_mm: 7,
                acquired_tick: 2,
                downstream_target: DownstreamRoutePoint::new(1, 10, 0).unwrap(),
                passage_range: passage_range(1, 0, 0, 0, 1),
                cells: &[RestoredConflictCell {
                    address: second_cell,
                    occupant: true,
                    cleared: false,
                }],
                downstream: &second_claims,
                duties: &[],
            },
        )
        .expect("second reservation");

    let mut index = vec![None; 4];
    let view = arbiter.persistence_view(&mut index).expect("valid view");
    assert_eq!(
        view.authority(first_owner)
            .expect("first authority")
            .downstream_claims()
            .map(|claim| claim.interval)
            .collect::<Vec<_>>(),
        first_claims
    );
    assert_eq!(
        view.authority(second_owner)
            .expect("second authority")
            .downstream_claims()
            .map(|claim| claim.interval)
            .collect::<Vec<_>>(),
        second_claims
    );
    assert_eq!(view.authority(first_owner).unwrap().reservation, first);
    assert_eq!(view.authority(second_owner).unwrap().reservation, second);
    assert!(view.authority(vehicle(0)).is_none());

    arbiter.release_vehicle(first_owner, 300);
    assert_eq!(arbiter.read().passage_stage(first_owner, first_cell), None);
    assert_eq!(
        arbiter.read().passage_stage(second_owner, second_cell),
        Some(ConflictPassageStage::Occupied),
    );
    let stale_generation = VehicleHandle::new(second_owner.index(), second_owner.generation() + 1);
    assert!(!arbiter.enter_passage(stale_generation, second_cell));
    assert_eq!(
        arbiter.clear_passage(stale_generation, second_cell, 400),
        None
    );
    let mut compacted_index = vec![None; 4];
    let compacted = arbiter
        .persistence_view(&mut compacted_index)
        .expect("view after stable retain");
    assert!(compacted.authority(first_owner).is_none());
    assert_eq!(
        compacted
            .authority(second_owner)
            .expect("retained authority")
            .downstream_claims()
            .map(|claim| claim.interval)
            .collect::<Vec<_>>(),
        second_claims
    );
}

#[test]
fn chinese_circular_red_is_permissive_but_directional_red_and_prohibitions_deny() {
    assert_eq!(
        interpret_gate_declaration(
            GateInterpretation::CnCircularRightTurn,
            GateProhibition::None,
            true,
            Some(SignalAspect::Red),
        ),
        Some(GatePolicyDecision::Candidate(GateCandidateKind::Permissive))
    );
    for interpretation in [
        GateInterpretation::DirectionalRightProtected,
        GateInterpretation::DirectionalRightPermissive,
    ] {
        assert_eq!(
            interpret_gate_declaration(
                interpretation,
                GateProhibition::None,
                true,
                Some(SignalAspect::Red),
            ),
            Some(GatePolicyDecision::DenyAndStop)
        );
    }
    for prohibition in [GateProhibition::Always, GateProhibition::OnRed] {
        assert_eq!(
            interpret_gate_declaration(
                GateInterpretation::CnCircularRightTurn,
                prohibition,
                true,
                Some(SignalAspect::Red),
            ),
            Some(GatePolicyDecision::DenyAndStop)
        );
    }
    assert_eq!(
        interpret_gate_declaration(
            GateInterpretation::CnCircularRightTurn,
            GateProhibition::None,
            false,
            None,
        ),
        None,
        "wrong binding fails closed instead of becoming uncontrolled"
    );
}

#[test]
fn candidate_order_consumes_coverage_min_priority_and_explicit_absence() {
    assert_eq!(coverage_min_priority([7, 2, 9]), Some(2));
    assert_eq!(coverage_min_priority([9, 7, 2]), Some(2));
    let mut keys = [
        ConflictCandidateOrderKey::new(GateCandidateKind::Permissive, None, 1, Some(1), 1),
        ConflictCandidateOrderKey::new(GateCandidateKind::Permissive, Some(4), 1, None, 2),
        ConflictCandidateOrderKey::new(
            GateCandidateKind::Permissive,
            coverage_min_priority([7, 2]),
            1,
            None,
            3,
        ),
        ConflictCandidateOrderKey::new(GateCandidateKind::Protected, Some(-100), 9, None, 4),
    ];
    keys.sort_unstable();
    assert_eq!(keys[0].vehicle_update_sequence, 4);
    assert_eq!(keys[1].vehicle_update_sequence, 2);
    assert_eq!(keys[2].vehicle_update_sequence, 3);
    assert_eq!(keys[3].vehicle_update_sequence, 1);
}

#[test]
fn repeated_locator_resets_first_eligible_tick() {
    let stable = stable_locator(0, 0);
    let first = ConflictPassageOccurrenceLocator::new(route(0), 0, 2, 0, address(0, 0, 0), stable);
    let repeated =
        ConflictPassageOccurrenceLocator::new(route(0), 2, 8, 3, address(0, 0, 0), stable);
    let state = ConflictEligibilityState::update(None, first, true, 10).unwrap();
    assert_eq!(
        ConflictEligibilityState::update(Some(state), first, true, 20)
            .unwrap()
            .first_eligible_tick(),
        10
    );
    assert_eq!(
        ConflictEligibilityState::update(Some(state), repeated, true, 20)
            .unwrap()
            .first_eligible_tick(),
        20
    );
    assert_eq!(
        ConflictEligibilityState::update(Some(state), first, false, 30),
        None
    );
}

#[test]
fn top_two_excludes_looping_subject_without_losing_other_owner() {
    let mut cell = ApproachFrontierCell::default();
    cell.insert_owner_reduced(vehicle(1), 10, ApproachEstimate::Finite(20));
    cell.insert_owner_reduced(vehicle(2), 11, ApproachEstimate::Finite(30));
    cell.insert_owner_reduced(vehicle(1), 10, ApproachEstimate::Finite(5));
    assert_eq!(
        cell.value_excluding(vehicle(1)),
        ApproachEstimate::Finite(30)
    );
    assert_eq!(
        cell.value_excluding(vehicle(2)),
        ApproachEstimate::Finite(5)
    );
}

#[test]
fn prepared_eta_matches_directed_reference_boundaries_and_random_inputs() {
    let distances = [
        0,
        1,
        999,
        1_000,
        10_000,
        u32::MAX as u64,
        (1_u64 << 53) - 1,
        1_u64 << 53,
        (1_u64 << 53) + 1,
        u64::MAX - 2_047,
        u64::MAX,
    ];
    for carry_um in [0, 1, 999, 1_000, u16::MAX] {
        for speed_mm_s in [0, 1, 10_000, u32::MAX] {
            for acceleration in [
                -1.0,
                -0.0,
                0.0,
                f32::from_bits(1),
                1.8,
                f32::MAX,
                f32::INFINITY,
                f32::NEG_INFINITY,
                f32::NAN,
            ] {
                for proof_horizon_ms in [0, 1, 1_001, 60_000, u64::MAX] {
                    let prepared = PreparedApproachEta::new(
                        carry_um,
                        speed_mm_s,
                        acceleration,
                        proof_horizon_ms,
                    );
                    for exact_distance_mm in distances {
                        let input = ApproachEtaInput {
                            exact_distance_mm,
                            carry_um,
                            speed_mm_s,
                            max_acceleration_m_s2: acceleration,
                            proof_horizon_ms,
                        };
                        assert_eq!(
                            prepared.map_or(ApproachEstimate::Unprovable, |value| {
                                value.lower_bound(exact_distance_mm)
                            }),
                            reference_approach_eta_lower_bound(input),
                            "input: {input:?}",
                        );
                    }
                }
            }
        }
    }
    let mut seed = 676_u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    for index in 0..100_000 {
        let input = ApproachEtaInput {
            exact_distance_mm: if index % 2 == 0 {
                next()
            } else {
                next() % 1_000_000
            },
            carry_um: (next() % 1_001) as u16,
            speed_mm_s: next() as u32,
            max_acceleration_m_s2: f32::from_bits(next() as u32),
            proof_horizon_ms: next() % 1_000_000,
        };
        assert_eq!(
            approach_eta_lower_bound(input),
            reference_approach_eta_lower_bound(input),
            "input: {input:?}"
        );
    }
    // 精确 horizon/reachable 临界值以及整数毫秒两侧。
    for horizon in [1, 10, 100, 1_000] {
        for distance in 0..=horizon * 2 + 2 {
            let input = ApproachEtaInput {
                exact_distance_mm: distance,
                carry_um: 0,
                speed_mm_s: 2_000,
                max_acceleration_m_s2: 0.0,
                proof_horizon_ms: horizon,
            };
            assert_eq!(
                approach_eta_lower_bound(input),
                reference_approach_eta_lower_bound(input)
            );
        }
    }
}

#[test]
fn eta_and_gap_boundaries_are_conservative() {
    assert_eq!(
        approach_eta_lower_bound(ApproachEtaInput {
            exact_distance_mm: u64::MAX,
            carry_um: 0,
            speed_mm_s: u32::MAX,
            max_acceleration_m_s2: 0.0,
            proof_horizon_ms: u64::MAX,
        }),
        ApproachEstimate::Unprovable,
        "u64::MAX rounds to 2^64 as f64 and must fail closed"
    );
    assert_eq!(
        finite_approach_estimate(u64::MAX as f64),
        None,
        "the saturating f64-to-u64 boundary is not a finite ETA"
    );
    assert_eq!(
        approach_eta_lower_bound(ApproachEtaInput {
            exact_distance_mm: 0,
            carry_um: 0,
            speed_mm_s: 0,
            max_acceleration_m_s2: 1.0,
            proof_horizon_ms: 1_001,
        }),
        ApproachEstimate::Finite(0)
    );
    assert_eq!(
        approach_eta_lower_bound(ApproachEtaInput {
            exact_distance_mm: 10_000,
            carry_um: 0,
            speed_mm_s: 0,
            max_acceleration_m_s2: 0.0,
            proof_horizon_ms: 1_001,
        }),
        ApproachEstimate::OutsideHorizon
    );
    assert_eq!(
        check_gap(
            500,
            ConflictLagReference::ActualClear(0),
            500,
            ApproachEstimate::Finite(1_000),
            1_000,
        ),
        Some(ConflictGapOutcome::LeadGap)
    );
    assert_eq!(
        check_gap(
            500,
            ConflictLagReference::ActualClear(0),
            500,
            ApproachEstimate::Finite(1_001),
            1_000,
        ),
        Some(ConflictGapOutcome::Accepted)
    );
    assert_eq!(
        check_gap(
            499,
            ConflictLagReference::ActualClear(0),
            500,
            ApproachEstimate::OutsideHorizon,
            1_000,
        ),
        Some(ConflictGapOutcome::LagGap)
    );
    assert_eq!(
        check_gap(
            499,
            ConflictLagReference::ActualClear(500),
            0,
            ApproachEstimate::OutsideHorizon,
            0,
        ),
        None,
        "future history is an invariant error"
    );
}

#[test]
fn cutover_floor_lag_uses_exact_elapsed_time() {
    for floor in [0, 104] {
        let reference = ConflictLagReference::CutoverFloor(floor);
        assert_eq!(
            check_gap(
                floor + 499,
                reference,
                500,
                ApproachEstimate::OutsideHorizon,
                1_000
            ),
            Some(ConflictGapOutcome::LagGap),
        );
        assert_eq!(
            check_gap(
                floor + 500,
                reference,
                500,
                ApproachEstimate::OutsideHorizon,
                1_000
            ),
            Some(ConflictGapOutcome::Accepted),
        );
        assert_eq!(
            check_gap(
                floor + 500,
                reference,
                500,
                ApproachEstimate::Finite(1_000),
                1_000
            ),
            Some(ConflictGapOutcome::LeadGap),
            "satisfying the cutover lag does not bypass the independent lead proof",
        );
    }
}

#[test]
fn exact_target_checks_occupied_lag_unprovable_and_lead_in_order() {
    let target = address(0, 0, 0);
    let mut arbiter = ConflictArbiter::new(vec![target], 3).unwrap();
    arbiter
        .insert_approach_owner_reduced(target, vehicle(2), 2, ApproachEstimate::Unprovable)
        .unwrap();
    assert_eq!(
        arbiter.evaluate_yield_target(vehicle(1), target, 10, 0, 0),
        Some(ConflictYieldOutcome::ApproachUnprovable)
    );
    let grant = arbiter
        .try_acquire(
            1,
            GrantResourceBundle {
                owner: vehicle(2),
                follower_gap_mm: 0,
                cells: &[target],
                downstream: &[DownstreamInterval::new(LaneEdgeOrdinal::from_raw(0), 0, 1).unwrap()],
                duties: &[],
                waiting_entitlement: None,
            },
        )
        .unwrap();
    assert_eq!(
        arbiter.evaluate_yield_target(vehicle(1), target, 10, 0, 0,),
        Some(ConflictYieldOutcome::Occupied)
    );
    let _commit = arbiter
        .commit_crossing(
            grant,
            passage_range(0, 0, 0, 0, 1),
            target,
            DownstreamRoutePoint::new(0, 1, 0).unwrap(),
        )
        .unwrap();
    assert_eq!(
        arbiter.clear_passage(vehicle(2), target, 100),
        Some(ConflictClearOutcome::ReservationReleased)
    );
    arbiter.clear_approach_frontier();
    assert_eq!(
        arbiter.evaluate_yield_target(vehicle(1), target, 599, 500, 0,),
        Some(ConflictYieldOutcome::LagGap)
    );
    assert_eq!(
        arbiter.evaluate_yield_target(vehicle(1), target, 600, 500, 0,),
        Some(ConflictYieldOutcome::Accepted)
    );
}

#[test]
fn bundle_is_all_or_nothing_and_release_waits_for_last_cell() {
    let a = address(0, 0, 0);
    let b = address(0, 0, 1);
    let c = address(1, 1, 0);
    let mut arbiter = ConflictArbiter::new(vec![c, b, a], 8).unwrap();
    let interval = DownstreamInterval::new(LaneEdgeOrdinal::from_raw(3), 10, 30).unwrap();
    let cells = [a, b];
    let downstream = [interval];
    let grant = arbiter
        .try_acquire(
            7,
            GrantResourceBundle {
                owner: vehicle(1),
                follower_gap_mm: 5,
                cells: &cells,
                downstream: &downstream,
                duties: &[],
                waiting_entitlement: Some(WaitingAdmissionEntitlement::new(
                    vehicle(1),
                    WaitingZoneOrdinal::from_raw(0),
                    7,
                )),
            },
        )
        .unwrap();
    assert_eq!(grant.waiting_zone, Some(WaitingZoneOrdinal::from_raw(0)));
    use WaitingDependencyNode::{Owner, Zone};
    let cycle_edges = [
        (Owner(1), Zone(WaitingZoneOrdinal::from_raw(0))),
        (Zone(WaitingZoneOrdinal::from_raw(0)), Owner(2)),
        (Owner(2), Zone(WaitingZoneOrdinal::from_raw(1))),
        (Zone(WaitingZoneOrdinal::from_raw(1)), Owner(1)),
    ];
    assert!(contains_multi_owner_waiting_cycle(&cycle_edges));
    let rejected = arbiter.try_acquire(
        7,
        GrantResourceBundle {
            owner: vehicle(2),
            follower_gap_mm: 5,
            cells: &[c],
            downstream: &[DownstreamInterval::new(LaneEdgeOrdinal::from_raw(3), 31, 40).unwrap()],
            duties: &[],
            waiting_entitlement: None,
        },
    );
    assert_eq!(
        rejected.err(),
        Some(ConflictAcquireError::NoGrant(
            ConflictResourceNoGrant::DownstreamClaimConflict
        ))
    );
    assert_eq!(
        arbiter
            .workspace
            .staged_cells
            .iter()
            .filter(|(_, owner, _)| *owner == vehicle(2))
            .count(),
        0,
        "failed bundle leaves no partial zone claim"
    );
    let commit = arbiter
        .commit_crossing(
            grant,
            passage_range(0, 3, 4, 0, 2),
            a,
            DownstreamRoutePoint::new(5, 10, 0).unwrap(),
        )
        .unwrap();
    let reservation = commit.reservation;
    assert_eq!(
        commit.waiting_admission,
        Some(WaitingZoneOrdinal::from_raw(0))
    );
    assert_eq!(reservation.acquired_tick(), 7);
    assert_eq!(reservation.passage_range().passage_count(), 2);
    assert_eq!(reservation.downstream_owner(), vehicle(1));
    assert_eq!(reservation.downstream_claim_count(), 1);
    let mut state = clearing_state(vehicle(1), reservation);
    assert!(arbiter.state_valid(&state));
    state
        .maneuver_traversal
        .as_mut()
        .expect("Clearing traversal")
        .maneuver_occurrence_index += 1;
    assert!(!arbiter.state_valid(&state));
    state
        .maneuver_traversal
        .as_mut()
        .expect("Clearing traversal")
        .maneuver_occurrence_index -= 1;
    state.waiting_membership = Some(crate::WaitingMembership {
        waiting_zone: WaitingZoneOrdinal::from_raw(0),
        admission_sequence: 0,
        release_hop: 4,
    });
    assert!(!arbiter.state_valid(&state));
    state.waiting_membership = None;
    assert_eq!(
        arbiter.clear_passage(vehicle(1), a, 800),
        Some(ConflictClearOutcome::Retained)
    );
    assert!(arbiter.state_valid(&state));
    assert_eq!(
        arbiter
            .owners()
            .filter(|owner| owner.reservation.is_some())
            .count(),
        1
    );
    assert_eq!(arbiter.committed.committed_downstream.len(), 1);
    assert!(arbiter.enter_passage(vehicle(1), b));
    assert_eq!(
        arbiter.clear_passage(vehicle(1), b, 900),
        Some(ConflictClearOutcome::ReservationReleased)
    );
    assert!(!arbiter.state_valid(&state));
    assert!(arbiter.owners().all(|owner| owner.reservation.is_none()));
    assert!(arbiter.committed.committed_downstream.is_empty());
    assert!(!arbiter.has_authority(vehicle(1)));
    arbiter.expire_unconsumed_grants();
    assert!(!arbiter.is_empty(), "last-clear history is W5 state");
    assert_eq!(
        arbiter.lag_reference(b),
        Some(ConflictLagReference::ActualClear(900))
    );
}

#[test]
fn downstream_clearance_uses_actual_length_and_integer_millimetre_target() {
    let edges = [LaneEdgeOrdinal::from_raw(0), LaneEdgeOrdinal::from_raw(1)];
    let lengths = [100, 100];
    let gate = DownstreamRoutePoint::new(0, 50, 0).unwrap();
    let clearance = DownstreamRoutePoint::new(0, 90, 0).unwrap();
    let exact = DownstreamRoutePoint::new(1, 10, 0).unwrap();
    let claims = downstream_claims(&edges, &lengths, gate, clearance, 20, exact)
        .expect("target equality passes");
    assert_eq!(
        claims,
        vec![
            DownstreamInterval::new(edges[0], 50, 100).unwrap(),
            DownstreamInterval::new(edges[1], 0, 10).unwrap(),
        ]
    );
    assert_eq!(
        downstream_claims(
            &edges,
            &lengths,
            gate,
            clearance,
            20,
            DownstreamRoutePoint::new(1, 9, 999).unwrap(),
        )
        .unwrap_err(),
        ConflictAcquireError::NoGrant(ConflictResourceNoGrant::DownstreamStorageBoundary)
    );
    assert_eq!(
        downstream_claims(
            &edges,
            &lengths,
            gate,
            clearance,
            111,
            DownstreamRoutePoint::new(1, 100, 0).unwrap(),
        )
        .unwrap_err(),
        ConflictAcquireError::NoGrant(ConflictResourceNoGrant::DownstreamStorageBoundary)
    );
}

#[test]
fn downstream_claims_merge_repeated_physical_edges_and_use_follower_gap() {
    let shared = LaneEdgeOrdinal::from_raw(0);
    let middle = LaneEdgeOrdinal::from_raw(1);
    let edges = [shared, middle, shared];
    let lengths = [100, 50];
    let claims = downstream_claims(
        &edges,
        &lengths,
        DownstreamRoutePoint::new(0, 20, 0).unwrap(),
        DownstreamRoutePoint::new(2, 10, 0).unwrap(),
        30,
        DownstreamRoutePoint::new(2, 40, 0).unwrap(),
    )
    .unwrap();
    assert_eq!(
        claims,
        vec![
            DownstreamInterval::new(shared, 0, 100).unwrap(),
            DownstreamInterval::new(middle, 0, 50).unwrap(),
        ]
    );

    let follower = DownstreamInterval::new(shared, 0, 10).unwrap();
    let leader = DownstreamInterval::new(shared, 15, 20).unwrap();
    assert!(!intervals_conflict(follower, 5, leader, 99));
    assert!(intervals_conflict(follower, 6, leader, 0));
    assert!(!intervals_conflict(leader, 99, follower, 5));
    assert!(intervals_conflict(leader, 0, follower, 6));
}

#[test]
fn historical_target_respects_single_floor_canonical_progress_and_next_gate() {
    let edges = [0, 1, 0, 2].map(LaneEdgeOrdinal::from_raw);
    let lengths = [100, 50, 70];
    let point = |hop, mm, carry| DownstreamRoutePoint::new(hop, mm, carry).unwrap();
    let single = downstream_claim_plan(point(0, 100, 0), point(1, 20, 0)).unwrap();
    let plan_to = |target, next| single.with_authorized_target(&edges, &lengths, next, target);
    for target in [point(1, 20, 0), point(1, 49, 0), point(2, 0, 0)] {
        assert_eq!(plan_to(target, Some(1)).unwrap().target(), target);
    }
    for target in [
        point(1, 19, 0),
        point(1, 20, 1),
        point(1, 50, 0),
        point(1, 51, 0),
        point(2, 1, 0),
        point(3, 0, 0),
        point(4, 0, 0),
    ] {
        assert_eq!(
            plan_to(target, Some(1)),
            Err(ConflictAcquireError::InvalidBundle)
        );
    }
    assert!(plan_to(point(3, 70, 0), None).is_ok());
    assert!(plan_to(point(3, 71, 0), None).is_err());
    assert!(plan_to(point(4, 0, 0), None).is_err());
}

#[test]
fn shared_ordinary_cells_keep_per_vehicle_claims_and_reject_an_outside_owner() {
    let cells = [address(0, 0, 0), address(0, 0, 1)];
    let other = address(0, 1, 0);
    let mut arbiter = ConflictArbiter::new(vec![cells[0], cells[1], other], 5).unwrap();
    let claims = [DownstreamInterval::new(LaneEdgeOrdinal::from_raw(0), 0, 10).unwrap()];
    let resource = |owner| GrantResourceBundle {
        owner,
        follower_gap_mm: 2,
        cells: &cells,
        downstream: &claims,
        duties: &[],
        waiting_entitlement: None,
    };
    let owners = [vehicle(0), vehicle(1), vehicle(2)];
    let a = arbiter.try_acquire(1, resource(owners[0])).unwrap();
    let b = arbiter
        .write()
        .try_acquire_with_platoon(1, resource(owners[1]), &owners[..1])
        .unwrap();
    let range = passage_range(0, 0, 0, 0, 2);
    let target = |n| DownstreamRoutePoint::new(1, n, 0).unwrap();
    // crossing 的提交顺序可与签发顺序相反。
    arbiter
        .commit_gate_crossing_deferred(b, range, target(15))
        .unwrap();
    arbiter
        .commit_gate_crossing_deferred(a, range, target(10))
        .unwrap();
    arbiter.expire_unconsumed_grants();
    assert_eq!(
        arbiter
            .write()
            .try_acquire_with_platoon(2, resource(owners[2]), &owners[..1])
            .err(),
        Some(ConflictAcquireError::NoGrant(
            ConflictResourceNoGrant::ConflictOccupied
        ))
    );
    let wrong = GrantResourceBundle {
        cells: &[other],
        ..resource(owners[2])
    };
    assert_eq!(
        arbiter
            .write()
            .try_acquire_with_platoon(2, wrong, &owners[..2])
            .err(),
        Some(ConflictAcquireError::NoGrant(
            ConflictResourceNoGrant::ConflictOccupied
        ))
    );
    let c = arbiter
        .write()
        .try_acquire_with_platoon(2, resource(owners[2]), &owners[..2])
        .unwrap();
    arbiter
        .commit_gate_crossing_deferred(c, range, target(20))
        .unwrap();
    arbiter.expire_unconsumed_grants();
    for owner in owners {
        for cell in cells {
            assert!(arbiter.read().reservation_has_cell(owner, cell));
            assert!(arbiter.enter_passage(owner, cell));
        }
    }
    assert!(arbiter.authority_owners_valid(|_| true, 1));
    arbiter.release_vehicle(owners[1], 10);
    assert!(!arbiter.read().reservation_has_cell(owners[1], cells[0]));
    assert_eq!(
        arbiter
            .read()
            .reservation(owners[2])
            .unwrap()
            .downstream_target(),
        target(20)
    );
    assert_eq!(
        arbiter.try_acquire(11, resource(vehicle(3))).err(),
        Some(ConflictAcquireError::NoGrant(
            ConflictResourceNoGrant::ConflictOccupied
        ))
    );
    for (owner, time) in [(owners[0], 12), (owners[2], 14)] {
        for cell in cells {
            assert!(arbiter.clear_passage_deferred(owner, cell, time).is_some());
        }
        arbiter.finish_releases();
        assert!(arbiter.authority_owners_valid(|_| true, 1));
    }
    assert_eq!(
        arbiter.read().lag_reference(cells[0]),
        Some(ConflictLagReference::ActualClear(14))
    );
    assert!(arbiter.try_acquire(15, resource(vehicle(3))).is_ok());
}

#[test]
fn repeated_edge_union_does_not_identify_the_platoon_target() {
    let a = LaneEdgeOrdinal::from_raw(0);
    let b = LaneEdgeOrdinal::from_raw(1);
    let edges = [a, b, a];
    let lengths = [100_000, 50_000];
    let gate = DownstreamRoutePoint::new(0, 0, 0).unwrap();
    let clearance = DownstreamRoutePoint::new(1, 48_000, 0).unwrap();
    let single = downstream_claim_target(&edges, &lengths, clearance, 4_500).unwrap();
    let following = downstream_claim_target(&edges, &lengths, clearance, 11_000).unwrap();
    assert_eq!(single, DownstreamRoutePoint::new(2, 2_500, 0).unwrap());
    assert_eq!(following, DownstreamRoutePoint::new(2, 9_000, 0).unwrap());

    let mut single_union = Vec::new();
    let mut following_union = Vec::new();
    derive_downstream_claims(&edges, &lengths, gate, single, &mut single_union).unwrap();
    derive_downstream_claims(&edges, &lengths, gate, following, &mut following_union).unwrap();
    assert_eq!(single_union, following_union);
    assert_eq!(
        single_union,
        [
            DownstreamInterval::new(a, 0, 100_000).unwrap(),
            DownstreamInterval::new(b, 0, 50_000).unwrap(),
        ]
    );
}

#[test]
fn crossing_retains_the_granted_occurrence_when_physical_claims_are_identical() {
    let a = LaneEdgeOrdinal::from_raw(0);
    let b = LaneEdgeOrdinal::from_raw(1);
    let edges = [a, b, a, b, a];
    let lengths = [100_000, 50_000];
    let gate = DownstreamRoutePoint::new(0, 0, 0).unwrap();
    let clearance = DownstreamRoutePoint::new(1, 48_000, 0).unwrap();
    let cell = address(0, 0, 0);
    let owner = vehicle(0);
    let union = [
        DownstreamInterval::new(a, 0, 100_000).unwrap(),
        DownstreamInterval::new(b, 0, 50_000).unwrap(),
    ];
    for (extension, hop, progress_mm) in [
        (2_000, 2, 0),
        (4_500, 2, 2_500),
        (11_000, 2, 9_000),
        (17_500, 2, 15_500),
        (152_000, 4, 0),
        (252_000, 4, 100_000),
    ] {
        let target = downstream_claim_target(&edges, &lengths, clearance, extension).unwrap();
        let mut claims = Vec::new();
        derive_downstream_claims(&edges, &lengths, gate, target, &mut claims).unwrap();
        assert_eq!(claims, union);
        let mut arbiter = ConflictArbiter::new(vec![cell], 1).unwrap();
        let grant = arbiter
            .try_acquire(
                1,
                GrantResourceBundle {
                    owner,
                    follower_gap_mm: 2_000,
                    cells: &[cell],
                    downstream: &claims,
                    duties: &[],
                    waiting_entitlement: None,
                },
            )
            .unwrap();
        arbiter
            .commit_crossing(grant, passage_range(0, 0, 0, 0, 1), cell, target)
            .unwrap();
        let stored = arbiter
            .read()
            .reservation(owner)
            .unwrap()
            .downstream_target();
        assert_eq!(
            stored,
            DownstreamRoutePoint::new(hop, progress_mm, 0).unwrap()
        );
    }
}

#[test]
fn capture_and_direct_digest_reject_authorized_endpoint_outside_its_recorded_claims() {
    let (mut world, owner) =
        crate::admin::format_admission::tests::world_with_conflict_reservation();
    let captured = world.capture_snapshot().unwrap();
    let reservation = world
        .state
        .committed
        .conflict
        .committed_owners
        .iter_mut()
        .find(|record| record.owner() == owner)
        .unwrap();
    let original = reservation.downstream_target();
    reservation.downstream_target.progress_mm += 1;
    assert_eq!(
        world.capture_snapshot(),
        Err(crate::SnapshotCaptureError::ConflictInvariantViolation)
    );
    assert!(matches!(
        world.direct_state_digest(crate::SnapshotDigestLimits::new(u64::MAX)),
        Err(crate::SnapshotDigestError::InvariantViolation(
            crate::StateInvariantViolation::ConflictAuthorityMismatch
        ))
    ));
    world
        .state
        .committed
        .conflict
        .committed_owners
        .iter_mut()
        .find(|record| record.owner() == owner)
        .unwrap()
        .downstream_target = original;
    assert_eq!(world.capture_snapshot().unwrap(), captured);
}

#[test]
fn downstream_claim_plan_exposes_raw_loop_capacity_before_union_merge() {
    let shared = LaneEdgeOrdinal::from_raw(0);
    let middle = LaneEdgeOrdinal::from_raw(1);
    let edges = [shared, middle, shared];
    let lengths = [100, 50];
    let plan = downstream_claim_plan(
        DownstreamRoutePoint::new(0, 20, 0).unwrap(),
        DownstreamRoutePoint::new(2, 40, 0).unwrap(),
    )
    .expect("valid repeated-edge plan");
    assert_eq!(plan.raw_interval_capacity(), 3);

    let mut undersized = Vec::with_capacity(2);
    assert_eq!(
        derive_downstream_claims_from_plan(&edges, &lengths, plan, &mut undersized),
        Err(ConflictAcquireError::Capacity)
    );

    let mut exact = Vec::with_capacity(plan.raw_interval_capacity());
    derive_downstream_claims_from_plan(&edges, &lengths, plan, &mut exact)
        .expect("exact raw capacity avoids hidden allocation");
    assert_eq!(
        exact,
        vec![
            DownstreamInterval::new(shared, 0, 100).unwrap(),
            DownstreamInterval::new(middle, 0, 50).unwrap(),
        ]
    );
}

#[test]
fn unique_address_uses_canonical_table_and_rejects_ambiguous_locator() {
    let zone = ConflictZoneOrdinal::from_raw(0);
    let stream = ParticipantStreamOrdinal::from_raw(0);
    let unique = address(0, 0, 0);
    let arbiter = ConflictArbiter::new(vec![unique], 1).expect("unique arbiter");
    assert_eq!(arbiter.unique_address(zone, stream), Some(unique));

    let ambiguous = ConflictArbiter::new(vec![unique, address(0, 0, 1)], 1)
        .expect("distinct passage addresses are valid");
    assert_eq!(ambiguous.unique_address(zone, stream), None);
    assert_eq!(
        ambiguous.unique_address(zone, ParticipantStreamOrdinal::from_raw(1)),
        None
    );
}

#[test]
fn checked_failure_never_partially_stages_a_bundle_or_crossing() {
    let cell = address(0, 0, 0);
    let interval = DownstreamInterval::new(LaneEdgeOrdinal::from_raw(0), 0, 10).unwrap();
    let mut arbiter = ConflictArbiter::new(vec![cell], 2).unwrap();
    arbiter.workspace.next_serial = u64::MAX;
    assert_eq!(
        arbiter
            .try_acquire(
                1,
                GrantResourceBundle {
                    owner: vehicle(1),
                    follower_gap_mm: 0,
                    cells: &[cell],
                    downstream: &[interval],
                    duties: &[],
                    waiting_entitlement: None,
                },
            )
            .err(),
        Some(ConflictAcquireError::Capacity)
    );
    assert!(arbiter.is_empty());
    arbiter.workspace.next_serial = 0;

    let grant = arbiter
        .try_acquire(
            1,
            GrantResourceBundle {
                owner: vehicle(1),
                follower_gap_mm: 0,
                cells: &[cell],
                downstream: &[DownstreamInterval::new(LaneEdgeOrdinal::from_raw(0), 0, 1).unwrap()],
                duties: &[],
                waiting_entitlement: None,
            },
        )
        .unwrap();
    assert_eq!(
        arbiter
            .commit_crossing(
                grant,
                passage_range(0, 0, 0, 0, 2),
                cell,
                DownstreamRoutePoint::new(0, 10, 0).unwrap()
            )
            .err(),
        Some(ConflictAcquireError::InvalidBundle)
    );
    assert_eq!(arbiter.workspace.staged_cells.len(), 1);
    assert!(arbiter.owners().all(|owner| owner.reservation.is_none()));
    assert!(arbiter.committed.committed_downstream.is_empty());
}

#[test]
fn crossing_requires_nonempty_downstream_claim() {
    let cell = address(0, 0, 0);
    let mut arbiter = ConflictArbiter::new(vec![cell], 1).unwrap();
    assert_eq!(
        arbiter
            .try_acquire(
                1,
                GrantResourceBundle {
                    owner: vehicle(1),
                    follower_gap_mm: 0,
                    cells: &[cell],
                    downstream: &[],
                    duties: &[],
                    waiting_entitlement: None,
                },
            )
            .err(),
        Some(ConflictAcquireError::InvalidBundle)
    );
    assert!(arbiter.is_empty(), "rejection must leave the ledger empty");
}

#[test]
fn staged_crossings_pre_reserve_every_later_commit() {
    let a = address(0, 0, 0);
    let b = address(1, 1, 0);
    let downstream_a = [DownstreamInterval::new(LaneEdgeOrdinal::from_raw(0), 0, 10).unwrap()];
    let downstream_b = [DownstreamInterval::new(LaneEdgeOrdinal::from_raw(1), 0, 10).unwrap()];
    let mut arbiter = ConflictArbiter::new(vec![a, b], 3).unwrap();
    let grant_a = arbiter
        .try_acquire(
            1,
            GrantResourceBundle {
                owner: vehicle(1),
                follower_gap_mm: 0,
                cells: &[a],
                downstream: &downstream_a,
                duties: &[],
                waiting_entitlement: None,
            },
        )
        .unwrap();
    let grant_b = arbiter
        .try_acquire(
            1,
            GrantResourceBundle {
                owner: vehicle(2),
                follower_gap_mm: 0,
                cells: &[b],
                downstream: &downstream_b,
                duties: &[],
                waiting_entitlement: None,
            },
        )
        .unwrap();

    assert!(arbiter.committed.committed_cells.capacity() >= 2);
    assert!(arbiter.committed.committed_downstream.capacity() >= 2);
    assert!(arbiter.committed.committed_owners.capacity() >= 2);
    arbiter
        .commit_crossing(
            grant_a,
            passage_range(0, 0, 0, 0, 1),
            a,
            DownstreamRoutePoint::new(0, 10, 0).unwrap(),
        )
        .unwrap();
    arbiter
        .commit_crossing(
            grant_b,
            passage_range(0, 1, 1, 1, 1),
            b,
            DownstreamRoutePoint::new(1, 10, 0).unwrap(),
        )
        .unwrap();
    assert_eq!(
        arbiter
            .owners()
            .filter(|owner| owner.reservation.is_some())
            .count(),
        2
    );
    assert_eq!(arbiter.owner_count(), 2);
}

#[test]
fn conflict_serial_rollback_keeps_committed_reservation_and_discards_old_grant() {
    let a = address(0, 0, 0);
    let b = address(1, 1, 0);
    let downstream_a = [DownstreamInterval::new(LaneEdgeOrdinal::from_raw(0), 0, 10).unwrap()];
    let downstream_b = [DownstreamInterval::new(LaneEdgeOrdinal::from_raw(1), 0, 10).unwrap()];
    let mut arbiter = ConflictArbiter::new(vec![a, b], 3).unwrap();
    arbiter.workspace.next_serial = u64::MAX - 2;
    let grant = arbiter
        .try_acquire(
            1,
            GrantResourceBundle {
                owner: vehicle(1),
                follower_gap_mm: 0,
                cells: &[a],
                downstream: &downstream_a,
                duties: &[],
                waiting_entitlement: None,
            },
        )
        .unwrap();
    let reservation = arbiter
        .commit_crossing(
            grant,
            passage_range(0, 0, 0, 0, 1),
            a,
            DownstreamRoutePoint::new(0, 10, 0).unwrap(),
        )
        .unwrap()
        .reservation;
    arbiter.expire_unconsumed_grants();
    assert_eq!(arbiter.workspace.next_serial, u64::MAX - 1);
    let checkpoint = arbiter.workspace.serial_checkpoint();
    let range = passage_range(0, 1, 1, 1, 1);
    {
        let grant = arbiter
            .try_acquire(
                2,
                GrantResourceBundle {
                    owner: vehicle(2),
                    follower_gap_mm: 0,
                    cells: &[b],
                    downstream: &downstream_b,
                    duties: &[],
                    waiting_entitlement: None,
                },
            )
            .unwrap();
        assert!(
            arbiter
                .read()
                .crossing_commit_preflight(
                    &grant,
                    range,
                    DownstreamRoutePoint::new(1, 10, 0).unwrap(),
                    Some(b)
                )
                .is_ok()
        );
        arbiter.write().discard_staged();
        assert_eq!(
            arbiter.workspace.next_serial,
            u64::MAX,
            "ordinary discard does not rewind serials"
        );
        assert_eq!(
            arbiter
                .read()
                .crossing_commit_preflight(
                    &grant,
                    range,
                    DownstreamRoutePoint::new(1, 10, 0).unwrap(),
                    Some(b)
                )
                .err(),
            Some(ConflictAcquireError::InvalidBundle)
        );
    }
    // 与 step 失败出口相同：旧凭证已离开作用域，然后才允许恢复并重试。
    arbiter.workspace.restore_serial(checkpoint);
    assert_eq!(arbiter.read().reservation(vehicle(1)), Some(reservation));
    let retry = arbiter
        .try_acquire(
            2,
            GrantResourceBundle {
                owner: vehicle(2),
                follower_gap_mm: 0,
                cells: &[b],
                downstream: &downstream_b,
                duties: &[],
                waiting_entitlement: None,
            },
        )
        .unwrap();
    arbiter
        .commit_crossing(
            retry,
            range,
            b,
            DownstreamRoutePoint::new(1, 10, 0).unwrap(),
        )
        .unwrap();
    arbiter.expire_unconsumed_grants();
    assert_eq!(arbiter.workspace.next_serial, u64::MAX);
    assert_eq!(arbiter.read().reservation(vehicle(1)), Some(reservation));
    assert!(arbiter.read().reservation(vehicle(2)).is_some());
}

#[test]
fn conflict_serial_exhaustion_does_not_override_occupied_or_invalid_bundle() {
    let a = address(0, 0, 0);
    let b = address(1, 1, 0);
    let downstream = [DownstreamInterval::new(LaneEdgeOrdinal::from_raw(0), 0, 10).unwrap()];
    let mut arbiter = ConflictArbiter::new(vec![a, b], 3).unwrap();
    arbiter.workspace.next_serial = u64::MAX - 1;
    let _grant = arbiter
        .try_acquire(
            1,
            GrantResourceBundle {
                owner: vehicle(1),
                follower_gap_mm: 0,
                cells: &[a],
                downstream: &downstream,
                duties: &[],
                waiting_entitlement: None,
            },
        )
        .unwrap();
    for (owner, expected) in [
        (
            vehicle(2),
            ConflictAcquireError::NoGrant(ConflictResourceNoGrant::ConflictOccupied),
        ),
        (vehicle(1), ConflictAcquireError::InvalidBundle),
    ] {
        assert_eq!(
            arbiter
                .try_acquire(
                    1,
                    GrantResourceBundle {
                        owner,
                        follower_gap_mm: 0,
                        cells: &[a],
                        downstream: &downstream,
                        duties: &[],
                        waiting_entitlement: None,
                    }
                )
                .err(),
            Some(expected)
        );
    }
}

#[test]
fn step_prepares_downstream_index_without_a_new_grant() {
    use crate::admin::cutover_migration::tests::{
        conflict_scale_revision, conflict_scale_world_with_identity,
    };
    let mut world = conflict_scale_world_with_identity(conflict_scale_revision(), 1, 1, 1_511_622);
    let car = world.live_vehicles()[0];
    world.step(crate::TickInput::new(4)).unwrap();
    let held = world.conflict_reservation(car).unwrap();
    assert!(
        !world
            .state
            .committed
            .conflict
            .committed_downstream
            .is_empty()
    );
    assert!(world.state.derived.conflict.downstream_index_dirty);
    world.step(crate::TickInput::new(4)).unwrap();
    assert_eq!(world.conflict_reservation(car), Some(held));
    assert!(!world.state.derived.conflict.downstream_index_dirty);
}

#[test]
fn unrelated_approach_queries_keep_the_prepared_index_after_staged_cleanup() {
    for count in [16_u32, 256] {
        let cells: Vec<_> = (0..count).map(|i| address(i, i, 0)).collect();
        let mut arbiter = ConflictArbiter::new(cells.clone(), count as usize).unwrap();
        let interval =
            |edge| DownstreamInterval::new(LaneEdgeOrdinal::from_raw(edge), 0, 10).unwrap();
        for (i, cell) in (0..count).zip(cells) {
            let grant = arbiter
                .try_acquire(
                    1,
                    GrantResourceBundle {
                        owner: vehicle(i),
                        follower_gap_mm: 2,
                        cells: &[cell],
                        downstream: &[interval(i)],
                        duties: &[],
                        waiting_entitlement: None,
                    },
                )
                .unwrap();
            arbiter
                .commit_crossing(
                    grant,
                    passage_range(0, i, 0, i, 1),
                    cell,
                    DownstreamRoutePoint::new(0, 10, 0).unwrap(),
                )
                .unwrap();
        }
        arbiter.expire_unconsumed_grants();
        let query = |arbiter: &ConflictArbiter, approaches: u32| {
            reset_conflict_work_counts();
            for i in 0..approaches {
                assert!(!arbiter.read().downstream_conflicts_except(
                    interval(count + i),
                    2,
                    |_| false
                ));
            }
            conflict_work_counts().downstream_interval_visits
        };
        // 冷索引回退逐条核验；把它也计入同一个访问预算。
        assert_eq!(query(&arbiter, 1), count as usize);
        arbiter
            .derived
            .ensure_downstream_index(&arbiter.committed)
            .unwrap();
        arbiter.write().discard_staged();
        for n in [8, 64] {
            let visits = query(&arbiter, n);
            assert!(
                visits > 0 && visits <= (n * (count.ilog2() + 2)) as usize,
                "claims={count}, queries={n}, visits={visits}"
            );
        }
    }
}

#[test]
fn batch_commit_and_last_clear_visit_resources_linearly_and_reuse_owner_slots() {
    const COUNT: u32 = 512;
    let addresses: Vec<_> = (0..COUNT).map(|index| address(index, index, 0)).collect();
    let mut arbiter = ConflictArbiter::new(addresses.clone(), COUNT as usize).unwrap();
    let mut grants = Vec::new();
    for (index, cell) in addresses.iter().copied().enumerate() {
        grants.push(
            arbiter
                .try_acquire(
                    1,
                    GrantResourceBundle {
                        owner: vehicle(index as u32),
                        follower_gap_mm: 2,
                        cells: &[cell],
                        downstream: &[DownstreamInterval::new(
                            LaneEdgeOrdinal::from_raw(index as u32),
                            0,
                            10,
                        )
                        .unwrap()],
                        duties: &[],
                        waiting_entitlement: None,
                    },
                )
                .unwrap(),
        );
    }
    reset_conflict_work_counts();
    for (index, grant) in grants.into_iter().enumerate().rev() {
        arbiter
            .commit_gate_crossing_deferred(
                grant,
                passage_range(0, index as u32, 0, index as u32, 1),
                DownstreamRoutePoint::new(0, 10, 0).unwrap(),
            )
            .unwrap();
    }
    arbiter.expire_unconsumed_grants();
    assert_authority(&arbiter, |owner| owner.index() < COUNT, true);
    // 中段 owner 失效或 cell 丢失 reservation：分段校验与整体一样拒绝。
    assert_authority(
        &arbiter,
        |owner| owner.index() < COUNT && owner.index() != 300,
        false,
    );
    let reserved = arbiter
        .committed
        .cells
        .iter()
        .enumerate()
        .filter(|(_, cell)| cell.reservations.count != 0)
        .nth(300)
        .map(|(index, _)| index)
        .unwrap();
    let saved = arbiter.committed.cells[reserved];
    arbiter.committed.cells[reserved].reservations = ConflictHolders::default();
    assert_authority(&arbiter, |owner| owner.index() < COUNT, false);
    arbiter.committed.cells[reserved] = saved;
    assert_authority(&arbiter, |owner| owner.index() < COUNT, true);
    for (index, cell) in addresses.iter().copied().enumerate().rev() {
        assert!(arbiter.enter_passage(vehicle(index as u32), cell));
        assert_eq!(
            arbiter.clear_passage_deferred(vehicle(index as u32), cell, 200),
            Some(ConflictClearOutcome::ReservationReleased)
        );
    }
    arbiter.finish_releases();
    assert_authority(&arbiter, |_| true, true);
    assert!(arbiter.committed.committed_cells.is_empty());
    assert!(conflict_work_counts().commit_resource_visits <= 5 * COUNT as usize);
    assert_eq!(conflict_work_counts().owner_record_moves, COUNT as usize);
    let reused = VehicleHandle::new(0, 1);
    let interval = [DownstreamInterval::new(LaneEdgeOrdinal::from_raw(0), 0, 10).unwrap()];
    arbiter
        .try_acquire(
            2,
            GrantResourceBundle {
                owner: reused,
                follower_gap_mm: 2,
                cells: &addresses[..1],
                downstream: &interval,
                duties: &[],
                waiting_entitlement: None,
            },
        )
        .unwrap();
    assert!(!arbiter.has_authority(vehicle(0)));
    assert!(arbiter.has_authority(reused));
}

#[test]
fn unused_grant_expires_without_committed_authority() {
    let cell = address(0, 0, 0);
    let mut arbiter = ConflictArbiter::new(vec![cell], 2).unwrap();
    let installed_bytes = arbiter.retained_logical_bytes();
    assert!(installed_bytes >= core::mem::size_of::<ConflictPassageAddress>() as u64);
    let _grant = arbiter
        .try_acquire(
            1,
            GrantResourceBundle {
                owner: vehicle(1),
                follower_gap_mm: 0,
                cells: &[cell],
                downstream: &[DownstreamInterval::new(LaneEdgeOrdinal::from_raw(0), 0, 1).unwrap()],
                duties: &[],
                waiting_entitlement: None,
            },
        )
        .unwrap();
    assert!(
        arbiter.retained_logical_bytes() > installed_bytes,
        "first actual arbitration must expose its lazily retained owner tables"
    );
    arbiter.expire_unconsumed_grants();
    assert!(arbiter.workspace.staged_cells.is_empty());
    assert!(arbiter.owners().all(|owner| owner.reservation.is_none()));
    assert!(arbiter.is_empty());
}

#[test]
fn pure_waiting_grant_consumes_entitlement_without_empty_reservation() {
    let mut arbiter = ConflictArbiter::new(Vec::new(), 2).unwrap();
    let zone = WaitingZoneOrdinal::from_raw(3);
    let grant = arbiter
        .try_acquire(
            9,
            GrantResourceBundle {
                owner: vehicle(1),
                follower_gap_mm: 0,
                cells: &[],
                downstream: &[],
                duties: &[],
                waiting_entitlement: Some(WaitingAdmissionEntitlement::new(vehicle(1), zone, 9)),
            },
        )
        .unwrap();
    assert_eq!(arbiter.consume_pure_waiting_grant(grant), Ok(zone));
    assert!(arbiter.owners().all(|owner| owner.reservation.is_none()));
    assert!(arbiter.committed.committed_downstream.is_empty());
    assert_eq!(
        arbiter
            .try_acquire(
                9,
                GrantResourceBundle {
                    owner: vehicle(1),
                    follower_gap_mm: 0,
                    cells: &[],
                    downstream: &[],
                    duties: &[],
                    waiting_entitlement: Some(WaitingAdmissionEntitlement::new(
                        vehicle(1),
                        zone,
                        9,
                    )),
                },
            )
            .err(),
        Some(ConflictAcquireError::InvalidBundle),
        "one vehicle can consume at most one new Waiting claim in a tick"
    );
    arbiter.expire_unconsumed_grants();
    assert!(arbiter.is_empty());
}

#[test]
fn waiting_cycle_requires_two_distinct_owners_in_one_scc() {
    use WaitingDependencyNode::{Owner, Zone};
    let mut oracle = WaitingCycleScratch::default();
    assert_eq!(oracle.retained_logical_bytes(), 0);
    assert!(
        !oracle
            .contains_multi_owner_cycle(&[(Owner(1), Zone(WaitingZoneOrdinal::from_raw(0)))])
            .unwrap()
    );
    assert!(oracle.retained_logical_bytes() > 0);
    assert!(contains_multi_owner_waiting_cycle(&[
        (Owner(1), Zone(WaitingZoneOrdinal::from_raw(0))),
        (Zone(WaitingZoneOrdinal::from_raw(0)), Owner(2)),
        (Owner(2), Zone(WaitingZoneOrdinal::from_raw(1))),
        (Zone(WaitingZoneOrdinal::from_raw(1)), Owner(1)),
    ]));
    assert!(!contains_multi_owner_waiting_cycle(&[
        (Owner(1), Zone(WaitingZoneOrdinal::from_raw(0))),
        (Zone(WaitingZoneOrdinal::from_raw(0)), Owner(1)),
    ]));
}
