use super::*;

#[test]
fn signal_aspect_staging_reservation_failure_fails_closed() {
    // full-spatial 带信号组（group_count > 0）：重绑表已在外层构建，
    // 迁移内的首次切换暂存预留即候选信号灯色切片。
    let world = installed_world(FULL_SPATIAL_LFCA, "fixture://signal-stage");
    let target = revision(FULL_SPATIAL_LFCA);
    let target_origin = *target.canonical_origin();
    let rebinding =
        CrossRevisionRebinding::build(world.state.binding.revision.identity(), target.identity())
            .unwrap();
    let result = with_staging_allocation_failure_after(0, || {
        migrate_structural_clone(
            &world.state,
            Arc::clone(&target),
            source_for(target_origin, "fixture://signal-stage-target"),
            &rebinding,
        )
    });
    assert_eq!(
        match result {
            Err(error) => error,
            Ok(_) => panic!("signal staging failure must fail closed"),
        },
        CutoverError::StagingAllocFailed
    );
}

#[test]
fn each_structural_staging_reservation_fails_closed_and_can_retry() {
    let world = installed_world(FULL_SPATIAL_LFCA, "fixture://waiting-stage");
    let target = revision(FULL_SPATIAL_LFCA);
    let origin = *target.canonical_origin();
    let rebinding =
        CrossRevisionRebinding::build(world.state.binding.revision.identity(), target.identity())
            .expect("rebinding");
    let before = world.capture_snapshot().expect("before");
    // 前两次为 committed/next signal；随后覆盖 Waiting 裁决权、独立队列首尾
    // （含 R6-2 已占存储聚合）、成员行及 scratch；
    // Conflict eligibility、authority 与 fixed-step scratch 继续走同一受检分配轴。
    for fail_after in 1..=26 {
        let result = with_staging_allocation_failure_after(fail_after, || {
            migrate_structural_clone(
                &world.state,
                Arc::clone(&target),
                source_for(origin, "fixture://waiting-stage-target"),
                &rebinding,
            )
        });
        assert_eq!(
            result.err(),
            Some(CutoverError::StagingAllocFailed),
            "structural allocation {fail_after}"
        );
        assert_eq!(world.capture_snapshot().expect("unchanged"), before);
    }
    let candidate = with_staging_allocation_failure_after(27, || {
        migrate_structural_clone(
            &world.state,
            target,
            source_for(origin, "fixture://waiting-stage-target"),
            &rebinding,
        )
    })
    .expect("all structural allocations succeeded");
    assert_eq!(
        candidate.committed.waiting_zones.len(),
        world.state.committed.waiting_zones.len()
    );
    assert_eq!(
        candidate.derived.waiting_links.len(),
        world.state.derived.waiting_links.len()
    );
    assert!(candidate.waiting_state_valid());
}

#[test]
fn virtual_parking_cutover_closes_capacity_identity_and_anchor_changes() {
    let (world, reserved, occupied) = virtual_parking_cutover_world();
    let facility = laneflow_static_contract::ParkingFacilityOrdinal::from_raw(0);
    let before = world.capture_snapshot().expect("base snapshot");

    for capacity in [4, 2] {
        let target = compiled_parking_revision(ParkingRevisionShape::Facility {
            capacity,
            entry_progress_m: 20.0,
        });
        let rebinding = CrossRevisionRebinding::build(
            world.state.binding.revision.identity(),
            target.identity(),
        )
        .expect("parking rebinding");
        let target_origin = *target.canonical_origin();
        let candidate = migrate_structural_clone(
            &world.state,
            target,
            source_for(target_origin, "fixture://parking-cutover-safe"),
            &rebinding,
        )
        .expect("capacity increase/exact decrease remains safe");
        let counts = candidate
            .parking_facility_counts(facility)
            .expect("candidate counts")
            .virtual_pool;
        assert_eq!(
            (counts.capacity, counts.reserved, counts.occupied),
            (u64::from(capacity), 1, 1)
        );
        assert!(matches!(
            candidate.parking_binding(reserved),
            Some(ParkingBinding::Reserved(reservation))
                if reservation.virtual_entry_selector()
                    == Some(VirtualEntryAnchorSelector::from_raw(0))
        ));
        assert_eq!(
            candidate.parking_binding(occupied),
            Some(ParkingBinding::Occupied(ParkingTarget::VirtualPool(
                facility
            )))
        );
        assert_eq!(candidate.derived.active_order, [reserved]);
    }

    let unsafe_capacity = compiled_parking_revision(ParkingRevisionShape::Facility {
        capacity: 1,
        entry_progress_m: 20.0,
    });
    let unsafe_rebinding = CrossRevisionRebinding::build(
        world.state.binding.revision.identity(),
        unsafe_capacity.identity(),
    )
    .expect("unsafe capacity rebinding");
    assert!(matches!(
        expect_migration_error(&world, unsafe_capacity, &unsafe_rebinding),
        CutoverError::ParkingRevalidationFailed { .. }
    ));
    assert_eq!(
        world.capture_snapshot().expect("after unsafe decrease"),
        before
    );

    let moved_anchor = compiled_parking_revision(ParkingRevisionShape::Facility {
        capacity: 3,
        entry_progress_m: 21.0,
    });
    let moved_rebinding = CrossRevisionRebinding::build(
        world.state.binding.revision.identity(),
        moved_anchor.identity(),
    )
    .expect("moved anchor rebinding");
    assert_eq!(
        expect_migration_error(&world, moved_anchor, &moved_rebinding),
        CutoverError::ParkingRevalidationFailed {
            vehicle: reserved.index()
        }
    );
    assert_eq!(
        world.capture_snapshot().expect("after moved anchor"),
        before
    );

    for shape in [
        ParkingRevisionShape::Missing,
        ParkingRevisionShape::WrongKind,
    ] {
        let target = compiled_parking_revision(shape);
        let rebinding = CrossRevisionRebinding::build(
            world.state.binding.revision.identity(),
            target.identity(),
        )
        .expect("missing target rebinding");
        assert_eq!(
            expect_migration_error(&world, target, &rebinding),
            CutoverError::UnmappableParkingFacility { base_facility: 0 }
        );
        assert_eq!(world.capture_snapshot().expect("zero publish"), before);
    }
}

#[test]
fn verify_semantic_diff_accepts_authentic_pairs() {
    let base = revision(BASE);
    let target = revision(TARGET);
    let descriptor = cross_revision_descriptor(
        *base.canonical_origin(),
        *target.canonical_origin(),
        lfsd_binding(LFSD_BYTES),
    );
    assert_eq!(
        descriptor.format_version(),
        CUTOVER_DESCRIPTOR_FORMAT_VERSION
    );
    assert_eq!(
        descriptor.verify_semantic_diff(
            LFSD_BYTES,
            *base.canonical_origin(),
            *target.canonical_origin()
        ),
        Ok(())
    );
}

#[test]
fn verify_semantic_diff_rejects_inconsistent_bytes() {
    let base = revision(BASE);
    let target = revision(TARGET);
    let base_origin = *base.canonical_origin();
    let target_origin = *target.canonical_origin();

    // 摘要不符：翻转一个字节但绑定保持原声明。
    let mut tampered = LFSD_BYTES.to_vec();
    let last = tampered.len() - 1;
    tampered[last] ^= 0x01;
    let descriptor =
        cross_revision_descriptor(base_origin, target_origin, lfsd_binding(LFSD_BYTES));
    assert_eq!(
        descriptor.verify_semantic_diff(&tampered, base_origin, target_origin),
        Err(crate::CutoverDescriptorError::SemanticDiffDigestMismatch)
    );

    // 长度不符。
    let wrong_length = SemanticDiffOriginBinding::new(
        SEMANTIC_DIFF_FORMAT_VERSION,
        lfsd_binding(LFSD_BYTES).semantic_diff_digest(),
        ExactByteLength::new(u64::try_from(LFSD_BYTES.len() + 1).expect("fits")),
    );
    let descriptor = cross_revision_descriptor(base_origin, target_origin, wrong_length);
    assert_eq!(
        descriptor.verify_semantic_diff(LFSD_BYTES, base_origin, target_origin),
        Err(
            crate::CutoverDescriptorError::SemanticDiffByteLengthMismatch {
                declared: u64::try_from(LFSD_BYTES.len() + 1).expect("fits"),
                actual: u64::try_from(LFSD_BYTES.len()).expect("fits"),
            }
        )
    );

    // 两侧 origin 对调：base 侧绑定比对失败。
    let descriptor =
        cross_revision_descriptor(base_origin, target_origin, lfsd_binding(LFSD_BYTES));
    assert_eq!(
        descriptor.verify_semantic_diff(LFSD_BYTES, target_origin, base_origin),
        Err(crate::CutoverDescriptorError::SemanticDiffBaseBindingMismatch)
    );
}

#[test]
fn rebinding_maps_retained_and_reports_removed_references() {
    let base = revision(BASE);
    let target = revision(TARGET);
    let rebinding = CrossRevisionRebinding::build(base.identity(), target.identity()).unwrap();
    let world = installed_world(BASE, "fixture://rebinding");
    let target_world = installed_world(TARGET, "fixture://rebinding-target");
    let doomed = unmappable_edge(&world, &rebinding);
    assert!(rebinding.lane_edge(doomed).is_none());
    let (entry, exit) = entry_exit(&world);
    for edge in [entry, exit] {
        let mapped = rebinding.lane_edge(edge).expect("retained edge maps");
        assert_eq!(
            stable_edge(&world.state, edge),
            stable_edge(&target_world.state, mapped)
        );
    }
    let (space_main, space_doomed) = parking_spaces(&world, &rebinding);
    assert!(rebinding.parking_space(space_doomed).is_none());
    assert!(rebinding.parking_space(space_main).is_some());

    // oracle 对：交通引用全部恒等映射（含 profile/类别）。
    let oracle_base = revision(ORACLE_BASE);
    let oracle_target = revision(ORACLE_TARGET);
    let oracle_rebinding =
        CrossRevisionRebinding::build(oracle_base.identity(), oracle_target.identity()).unwrap();
    let oracle_world = installed_world(ORACLE_BASE, "fixture://oracle-rebinding");
    let (entry, exit) = entry_exit(&oracle_world);
    for edge in [entry, exit] {
        assert_eq!(oracle_rebinding.lane_edge(edge), Some(edge));
    }
    let count = oracle_world
        .traffic()
        .entity_counts()
        .count(EntityKind::ParkingSpace);
    for raw in 0..count {
        let space = ParkingSpaceOrdinal::from_raw(raw);
        assert_eq!(oracle_rebinding.parking_space(space), Some(space));
    }
    let profile_count = oracle_world
        .traffic()
        .entity_counts()
        .count(EntityKind::VehicleProfile);
    for raw in 0..profile_count {
        let profile = VehicleProfileOrdinal::from_raw(raw);
        assert_eq!(oracle_rebinding.vehicle_profile(profile), Some(profile));
    }
}

#[test]
fn candidate_tables_carry_install_parity_capacity_headroom() {
    let mut world = installed_world(BASE, "fixture://headroom");
    let (entry, _exit) = entry_exit(&world);
    let route = world
        .register_route(RouteRegisterInput::new(vec![entry]))
        .expect("route");
    spawn_on(&mut world, route, 10_000, 5_000);
    let target_revision = revision(TARGET);
    let rebinding = CrossRevisionRebinding::build(
        world.state.binding.revision.identity(),
        target_revision.identity(),
    )
    .unwrap();
    let target_origin = *target_revision.canonical_origin();
    let candidate = migrate_structural_clone(
        &world.state,
        Arc::clone(&target_revision),
        source_for(target_origin, "fixture://headroom-target"),
        &rebinding,
    )
    .expect("migrate");
    // 与 install 同构：晋升后的世界在配置容量内的命令不触发无检分配。
    let route_capacity = usize::try_from(candidate.binding.config.route_capacity()).unwrap();
    let vehicle_capacity = usize::try_from(candidate.binding.config.vehicle_capacity()).unwrap();
    assert!(candidate.committed.routes.capacity() >= route_capacity);
    assert!(candidate.committed.free_routes.capacity() >= route_capacity);
    assert!(candidate.committed.vehicles.capacity() >= vehicle_capacity);
    assert!(candidate.committed.free_vehicles.capacity() >= vehicle_capacity);
    assert!(candidate.committed.live_order.capacity() >= vehicle_capacity);
    assert!(candidate.derived.active_order.capacity() >= vehicle_capacity);
    assert!(candidate.committed.parking.binding_slot_len() >= vehicle_capacity);
}

#[test]
fn completed_vehicle_off_route_end_fails_revalidation() {
    // Completed 恰在末边末端（恢复侧 InvalidCompletedState 同判据）：
    // 任意非末端形态——含目标加长末边后旧端点成为中段——都不可映射。
    let mut world = installed_world(BASE, "fixture://completed-end");
    let (entry, _exit) = entry_exit(&world);
    let route = world
        .register_route(RouteRegisterInput::new(vec![entry]))
        .expect("route");
    let handle = spawn_on(&mut world, route, 10_000, 5_000);
    let target_revision = revision(TARGET);
    let rebinding = CrossRevisionRebinding::build(
        world.state.binding.revision.identity(),
        target_revision.identity(),
    )
    .unwrap();
    let target_origin = *target_revision.canonical_origin();
    let mut candidate = migrate_structural_clone(
        &world.state,
        Arc::clone(&target_revision),
        source_for(target_origin, "fixture://completed-end-target"),
        &rebinding,
    )
    .expect("active vehicle migration succeeds");
    let index = usize::try_from(handle.index()).expect("index");
    candidate
        .committed
        .vehicles
        .slot_mut(index)
        .state
        .as_mut()
        .expect("vehicle")
        .status = VehicleStatus::Completed;
    assert_eq!(
        revalidate_vehicle_on(&mut candidate, handle),
        Err(CutoverError::VehicleRevalidationFailed {
            vehicle: handle.index()
        })
    );
    // 恰在末端（目标 entry 60 m = 60_000 mm）即恢复兼容。
    candidate
        .committed
        .vehicles
        .slot_mut(index)
        .state
        .as_mut()
        .expect("vehicle")
        .progress_mm = 60_000;
    assert_eq!(revalidate_vehicle_on(&mut candidate, handle), Ok(()));
}

#[test]
fn migrate_happy_world_preserves_handles_and_logical_state() {
    let mut world = installed_world(BASE, "fixture://migration-base");
    let (entry, _exit) = entry_exit(&world);
    // 快乐路径使用单边路线：target 对 exit 追加了 passenger-car 拒绝，
    // 含 exit 的后缀在重验证时必然被拒（那是访问翻转用例的舞台）。
    let route = world
        .register_route(RouteRegisterInput::new(vec![entry]))
        .expect("route");
    let leader = spawn_on(&mut world, route, 20_000, 5_000);
    // Completed 必须恰在末端：base entry 100 m，target 缩至 60 m——
    // 停在目标末端（60_000 mm）对两侧判据同时成立。
    let completed = spawn_on(&mut world, route, 60_000, 5_000);
    let target_revision = revision(TARGET);
    let rebinding = CrossRevisionRebinding::build(
        world.state.binding.revision.identity(),
        target_revision.identity(),
    )
    .unwrap();
    let (space_main, _) = parking_spaces(&world, &rebinding);
    let parked = world
        .spawn_parked_vehicle(
            ParkedVehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 2_000),
            ParkingTarget::ExplicitSpace(space_main),
        )
        .expect("parking")
        .vehicle;
    let completed_index = usize::try_from(completed.index()).expect("index");
    world
        .state
        .committed
        .vehicles
        .slot_mut(completed_index)
        .state
        .as_mut()
        .expect("completed")
        .status = VehicleStatus::Completed;
    world.state.rebuild_active_order();
    assert!(!world.state.derived.active_order.contains(&completed));
    for _ in 0..2 {
        world.step(TickInput::new(100)).expect("step");
    }

    let target_origin = *target_revision.canonical_origin();
    let candidate = migrate_structural_clone(
        &world.state,
        Arc::clone(&target_revision),
        source_for(target_origin, "fixture://migration-target"),
        &rebinding,
    )
    .expect("migration succeeds");

    // 根与来源换绑；句柄恒等；整值状态逐字段保持。
    assert!(Arc::ptr_eq(&candidate.binding.revision, &target_revision));
    for handle in [leader, completed, parked] {
        let before = world.state.vehicle_state(handle).expect("vehicle");
        let after = candidate.vehicle_state(handle).expect("vehicle");
        assert_eq!(before.handle, after.handle);
        assert_eq!(before.route, after.route);
        assert_eq!(before.route_edge_index, after.route_edge_index);
        assert_eq!(before.progress_mm, after.progress_mm);
        assert_eq!(before.carry_um, after.carry_um);
        assert_eq!(before.speed_mm_s, after.speed_mm_s);
        assert_eq!(before.length_mm, after.length_mm);
        assert_eq!(before.status, after.status);
        assert_eq!(
            stable_profile(&world.state, before.profile),
            stable_profile(&candidate, after.profile)
        );
    }
    // 位姿批次按稳定引用逐点相等。
    assert_eq!(
        stable_pose_batch(&world.state),
        stable_pose_batch(&candidate)
    );
    // 停车占用按稳定车位保持。
    let mapped_space = rebinding.parking_space(space_main).expect("retained space");
    assert_eq!(
        candidate.committed_parking_occupant(mapped_space),
        Some(parked)
    );
    // 候选在新修订上继续确定性步进。
    let mut candidate = candidate;
    candidate
        .step(TickInput::new(100), None)
        .expect("candidate steps");
    assert_eq!(candidate.tick_index(), world.tick_index() + 1);
}

#[test]
fn migrate_fails_closed_on_missing_edge_reference() {
    let mut world = installed_world(BASE, "fixture://migration-base");
    let rebinding_probe = revision(TARGET);
    let rebinding = CrossRevisionRebinding::build(
        world.state.binding.revision.identity(),
        rebinding_probe.identity(),
    )
    .unwrap();
    let doomed = unmappable_edge(&world, &rebinding);
    let route = world
        .register_route(RouteRegisterInput::new(vec![doomed]))
        .expect("single-edge route");
    spawn_on(&mut world, route, 1_000, 5_000);
    assert_eq!(
        expect_migration_error(&world, revision(TARGET), &rebinding),
        CutoverError::UnmappableLaneEdge {
            base_edge: doomed.raw()
        }
    );
}

#[test]
fn migrate_fails_closed_on_missing_parking_reference() {
    let mut world = installed_world(BASE, "fixture://migration-base");
    let (entry, exit) = entry_exit(&world);
    let route = world
        .register_route(RouteRegisterInput::new(vec![entry, exit]))
        .expect("route");
    let target_revision = revision(TARGET);
    let rebinding = CrossRevisionRebinding::build(
        world.state.binding.revision.identity(),
        target_revision.identity(),
    )
    .unwrap();
    let (_, space_doomed) = parking_spaces(&world, &rebinding);
    world
        .spawn_parked_vehicle(
            ParkedVehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 1_000),
            ParkingTarget::ExplicitSpace(space_doomed),
        )
        .expect("park on doomed space");
    assert_eq!(
        expect_migration_error(&world, target_revision, &rebinding),
        CutoverError::UnmappableParkingSpace {
            base_space: space_doomed.raw()
        }
    );
}

#[test]
fn migrate_fails_closed_on_shortened_edge_progress() {
    let mut world = installed_world(BASE, "fixture://migration-base");
    let (entry, exit) = entry_exit(&world);
    let route = world
        .register_route(RouteRegisterInput::new(vec![entry, exit]))
        .expect("route");
    // base 侧 entry 长 100 m，target 缩为 60 m：80 m 进度合法生成但重绑越界。
    let vehicle = spawn_on(&mut world, route, 80_000, 5_000);
    let target_revision = revision(TARGET);
    let rebinding = CrossRevisionRebinding::build(
        world.state.binding.revision.identity(),
        target_revision.identity(),
    )
    .unwrap();
    assert_eq!(
        expect_migration_error(&world, target_revision, &rebinding),
        CutoverError::VehicleRevalidationFailed {
            vehicle: vehicle.index()
        }
    );
}

#[test]
fn migrate_fails_closed_on_lowered_speed_limit() {
    let mut world = installed_world(BASE, "fixture://migration-base");
    let (entry, exit) = entry_exit(&world);
    let route = world
        .register_route(RouteRegisterInput::new(vec![entry, exit]))
        .expect("route");
    // base 限速 20 m/s，target 降为 8 m/s：15 m/s 合法生成但重绑超速。
    let vehicle = spawn_on(&mut world, route, 10_000, 15_000);
    let target_revision = revision(TARGET);
    let rebinding = CrossRevisionRebinding::build(
        world.state.binding.revision.identity(),
        target_revision.identity(),
    )
    .unwrap();
    assert_eq!(
        expect_migration_error(&world, target_revision, &rebinding),
        CutoverError::VehicleRevalidationFailed {
            vehicle: vehicle.index()
        }
    );
}

#[test]
fn migrate_fails_closed_on_newly_denied_suffix_access() {
    let mut world = installed_world(BASE, "fixture://migration-base");
    let (entry, exit) = entry_exit(&world);
    let route = world
        .register_route(RouteRegisterInput::new(vec![entry, exit]))
        .expect("route");
    let vehicle = spawn_on(&mut world, route, 10_000, 5_000);
    let target_revision = revision(TARGET);
    let rebinding = CrossRevisionRebinding::build(
        world.state.binding.revision.identity(),
        target_revision.identity(),
    )
    .unwrap();
    assert_eq!(
        expect_migration_error(&world, target_revision, &rebinding),
        CutoverError::VehicleRevalidationFailed {
            vehicle: vehicle.index()
        }
    );
}

#[test]
fn migrate_fails_closed_on_profile_length_drift() {
    // profile 漂移对：target 仅改 standard-car 车长（4.5 m → 6.0 m）。
    // 直移保留存量车长会与 save/restore 的派生态分歧（length 不入
    // 摘要、静默漂移），按不可映射整体失败关闭。
    let mut world = installed_world(PROFILE_BASE, "fixture://drift-base");
    let (entry, exit) = entry_exit(&world);
    let route = world
        .register_route(RouteRegisterInput::new(vec![entry, exit]))
        .expect("route");
    let vehicle = spawn_on(&mut world, route, 10_000, 5_000);
    let target_revision = revision(PROFILE_TARGET);
    let rebinding = CrossRevisionRebinding::build(
        world.state.binding.revision.identity(),
        target_revision.identity(),
    )
    .unwrap();
    assert_eq!(
        expect_migration_error(&world, target_revision, &rebinding),
        CutoverError::ProfileDerivationMismatch {
            vehicle: vehicle.index()
        }
    );
}

#[test]
fn migrate_fails_closed_on_profile_class_drift() {
    // class 漂移（手注入第二个类别序数模拟 target profile 改派类别）：
    // 直移保留存量类别会使迁移后世界的存档在恢复侧被
    // ProfileClassMismatch 拒绝，同样按不可映射失败关闭。
    let mut world = installed_world(BASE, "fixture://migration-base");
    let (entry, _exit) = entry_exit(&world);
    let route = world
        .register_route(RouteRegisterInput::new(vec![entry]))
        .expect("route");
    let vehicle = spawn_on(&mut world, route, 1_000, 5_000);
    let other_class = {
        let count = world
            .traffic()
            .entity_counts()
            .count(EntityKind::ParticipantClass);
        let current = world.state.vehicle_state(vehicle).expect("vehicle").class();
        (0..count)
            .map(laneflow_static_contract::ParticipantClassOrdinal::from_raw)
            .find(|class| *class != current)
            .expect("fixture exposes a second class")
    };
    let index = usize::try_from(vehicle.index()).expect("index");
    world
        .state
        .committed
        .vehicles
        .slot_mut(index)
        .state
        .as_mut()
        .expect("vehicle")
        .class = other_class;
    let target_revision = revision(TARGET);
    let rebinding = CrossRevisionRebinding::build(
        world.state.binding.revision.identity(),
        target_revision.identity(),
    )
    .unwrap();
    assert_eq!(
        expect_migration_error(&world, target_revision, &rebinding),
        CutoverError::ProfileDerivationMismatch {
            vehicle: vehicle.index()
        }
    );
}

#[test]
fn migrated_oracle_world_steps_identically_to_unmigrated() {
    let mut world = installed_world(ORACLE_BASE, "fixture://oracle-base");
    let (entry, exit) = entry_exit(&world);
    let route = world
        .register_route(RouteRegisterInput::new(vec![entry, exit]))
        .expect("route");
    spawn_on(&mut world, route, 20_000, 5_000);
    spawn_on(&mut world, route, 2_000, 5_000);
    for _ in 0..2 {
        world.step(TickInput::new(100)).expect("step");
    }
    let target_revision = revision(ORACLE_TARGET);
    let rebinding = CrossRevisionRebinding::build(
        world.state.binding.revision.identity(),
        target_revision.identity(),
    )
    .unwrap();
    let target_origin = *target_revision.canonical_origin();
    let mut candidate = migrate_structural_clone(
        &world.state,
        Arc::clone(&target_revision),
        source_for(target_origin, "fixture://oracle-target"),
        &rebinding,
    )
    .expect("identity migration succeeds");
    assert_ne!(
        world.revision().canonical_origin().network_revision(),
        candidate.revision().canonical_origin().network_revision()
    );

    // 切换边界：已提交状态逐点一致（恒等 oracle，验收标准第二条）。
    let assert_same = |world: &TrafficWorld, candidate: &WorldState| {
        assert_committed_logical_state_equal(&world.state, candidate);
    };
    assert_same(&world, &candidate);
    // 继续步进仍逐点一致（交通语义段逐字节相等的直接推论）。
    for _ in 0..4 {
        world.step(TickInput::new(100)).expect("base step");
        candidate
            .step(TickInput::new(100), None)
            .expect("candidate step");
        assert_same(&world, &candidate);
    }
}
