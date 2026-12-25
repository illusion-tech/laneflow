//! #1610 持有横移预约、无新申请时的逐拍成本。
use super::*;
use stats_alloc::Region;

fn changing_world(scale: u32, dt: u32) -> LaneChange {
    changing_clusters(scale, dt, 1)
}

/// 每簇两辆换道车争用同一中道；不同簇的横移可以同时进行。
fn changing_clusters(scale: u32, dt: u32, clusters: u32) -> LaneChange {
    use laneflow_synth_generator::{Case, Identity, LaneChangeParams, Provenance, generate};
    let case = Case::LaneChange(LaneChangeParams {
        clusters,
        changers_per_cluster: 2,
    });
    let bundle = generate(
        Identity::new(scale, case, dt).unwrap(),
        Provenance {
            source_commit: "1".repeat(40),
            generator_commit: "2".repeat(40),
        },
    )
    .unwrap();
    LaneChange::new(&bundle, execution_config("1"))
}

/// 目标边起点处的车身，向上游查找时只在要求时才走到登记横移的源边。
#[test]
fn an_upstream_search_reaches_across_a_registered_handoff_only_on_request() {
    use crate::kernel::placement::OccupiedBody;
    let mut sample = changing_world(10_000, 33);
    let (route, source, edges) = sample
        .routes
        .iter()
        .find_map(|route| {
            let compiled = sample.world.state.compiled_route(*route)?;
            let &(source, _) = compiled.handoff_windows().first()?;
            let edges = [0, 1].map(|next| compiled.edges[source as usize + next]);
            Some((*route, source, edges))
        })
        .unwrap();
    for across in [false, true] {
        let seen = std::cell::RefCell::new(Vec::new());
        let body = OccupiedBody {
            route,
            cursor: source + 1,
            front_mm: 0,
            length_mm: 0,
        };
        let state = &mut sample.world.state;
        let found = state.search_upstream(body, 5_000, across, |_, window, _| {
            seen.borrow_mut().push(window.edge);
            Ok(false)
        });
        assert_eq!(found.ok(), Some(Vec::new()));
        let seen = seen.into_inner();
        assert!(seen.contains(&edges[1]));
        assert_eq!(seen.contains(&edges[0]), across);
    }
}

/// 推进到首个预约获准；此后只续行，不再提交新申请。
fn until_granted(sample: &mut LaneChange, tick: TickInput) {
    while sample.world.committed_handoff_vehicles().next().is_none() {
        let requests = sample.requests();
        sample
            .world
            .step_with_route_handoffs(tick, &requests)
            .unwrap();
    }
}

#[test]
fn continuation_reuses_commit_buffers_and_protection_slots() {
    let mut sample = changing_world(10_000, 16);
    let tick = TickInput::new(16);
    until_granted(&mut sample, tick);
    // 两份提交缓冲交替使用，两个记录槽也交替使用，各自首次建立一次；此后只在容量
    // 增长时才换用新的内存块。
    let mut buffers = std::collections::BTreeMap::new();
    let mut slots = std::collections::BTreeMap::new();
    let (mut ticks, mut buffer_growth, mut slot_growth) = (0, 0, 0);
    let seen = |map: &mut std::collections::BTreeMap<usize, usize>, ptr, cap| {
        let fresh = !map.contains_key(&ptr);
        let grown = fresh && map.len() >= 2;
        if grown {
            assert!(map.values().all(|&c| c < cap), "{ptr:#x} cap={cap} {map:?}");
        }
        map.insert(ptr, cap);
        u32::from(grown)
    };
    while ticks < 150 {
        sample.world.step_with_route_handoffs(tick, &[]).unwrap();
        let handoffs = &sample.world.state.committed.handoffs;
        let Some(record) = handoffs.first() else {
            break;
        };
        ticks += 1;
        buffer_growth += seen(
            &mut buffers,
            handoffs.as_ptr() as usize,
            handoffs.capacity(),
        );
        slot_growth += seen(
            &mut slots,
            record.protections.as_ptr() as usize,
            record.protections.capacity(),
        );
    }
    assert_eq!(ticks, 150);
    // 只有一项横移，提交缓冲无需扩容；保护区至多随所覆盖的路段增多扩容数次。
    assert_eq!(buffer_growth, 0);
    assert!(slot_growth <= 4, "{slot_growth}");
}

/// 子进程单线程独占进程级分配计数，避免并行测试污染 P7 窗口。
#[test]
fn commit_phase_does_not_allocate_while_handoffs_start_continue_and_finish() {
    if std::env::var_os("LFRT_HANDOFF_P7_EVIDENCE").is_some() {
        run_commit_phase_evidence();
        return;
    }
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .env("LFRT_HANDOFF_P7_EVIDENCE", "1")
        .arg("kernel::lf_synth_contract::lane_change_retry::continuation::commit_phase_does_not_allocate_while_handoffs_start_continue_and_finish")
        .arg("--exact")
        .arg("--nocapture")
        .arg("--test-threads=1")
        .status()
        .expect("spawn evidence child process");
    assert!(status.success(), "P7 证据子进程必须成功退出");
}

fn run_commit_phase_evidence() {
    // 两簇各有两辆换道车同拍申请，两簇的横移同时进行。新世界的槽池为空；首次续行、
    // 完成和并发横移时，槽池扩容都须在暂存阶段完成，P7 提交窗口始终零分配。
    let mut sample = changing_clusters(10_000, 16, 2);
    let tick = TickInput::new(16);
    let (mut held, mut most, mut finished) = (0u32, 0usize, false);
    for _ in 0..1_400 {
        let requests = sample.requests();
        sample
            .world
            .step_with_route_handoffs(tick, &requests)
            .unwrap();
        let active = sample.world.committed_handoff_vehicles().count();
        assert_eq!(
            crate::kernel::tick::last_commit_alloc_window(),
            Some((0, 0)),
            "tick={} active={active}",
            sample.world.tick_index()
        );
        held += u32::from(active > 0);
        finished |= most > active;
        most = most.max(active);
        if finished && active == 0 {
            break;
        }
    }
    assert!(
        held > 100 && most == 2 && finished,
        "{held} {most} {finished}"
    );
}

#[test]
fn failed_continuation_cleanup_moves_staged_records_into_the_reserved_pool() {
    // 暂存出本拍记录后注入失败：清理只把记录移回已预留的槽池，重试与未失败的世界相同。
    let mut failure = changing_world(10_000, 16);
    let mut fresh = changing_world(10_000, 16);
    let tick = TickInput::new(16);
    for sample in [&mut failure, &mut fresh] {
        until_granted(sample, tick);
        sample.world.step_with_route_handoffs(tick, &[]).unwrap();
    }
    let before = failure.world.capture_snapshot().unwrap();
    STEP_FAILPOINT.with(|slot| slot.set(Some(StepFailpoint::AfterTransitions)));
    failure
        .world
        .step_with_route_handoffs(tick, &[])
        .expect_err("注入失败拍必须失败");
    assert!(STEP_FAILPOINT.with(|slot| slot.get().is_none()));
    assert_eq!(
        encode_lfrs(&failure.world.capture_snapshot().unwrap()),
        encode_lfrs(&before)
    );
    let slots = &failure.world.state.workspace.handoff_buffers.slots;
    assert!(!slots.pool.is_empty());
    for sample in [&mut failure, &mut fresh] {
        sample.world.step_with_route_handoffs(tick, &[]).unwrap();
    }
    assert_eq!(
        encode_lfrs(&failure.world.capture_snapshot().unwrap()),
        encode_lfrs(&fresh.world.capture_snapshot().unwrap())
    );
}

#[test]
#[ignore = "manual: run alone, process-wide allocation counter"]
fn continuation_allocation_profile() {
    for (scale, dt) in [(10_000, 16), (100_000, 33)] {
        let mut sample = changing_world(scale, dt);
        let tick = TickInput::new(u64::from(dt));
        let (mut ticks, mut allocating, mut allocations, mut bytes) = (0u32, 0u32, 0usize, 0usize);
        // 两辆换道车依次进行，第二辆续行时记录槽与缓冲均已建立。
        for round in 0..2 {
            until_granted(&mut sample, tick);
            while sample.world.committed_handoff_vehicles().next().is_some() {
                let region = Region::new(crate::kernel::stage_attribution::GLOBAL);
                sample.world.step_with_route_handoffs(tick, &[]).unwrap();
                let change = region.change();
                ticks += 1;
                let n = change.allocations + change.reallocations;
                if n > 0 {
                    println!(
                        "  round={round} tick={} allocations={} reallocations={} bytes={}",
                        sample.world.tick_index(),
                        change.allocations,
                        change.reallocations,
                        change.bytes_allocated,
                    );
                }
                allocating += u32::from(n > 0);
                allocations += n;
                bytes += change.bytes_allocated + change.bytes_reallocated.max(0) as usize;
            }
        }
        println!(
            "continuation scale={scale} dt={dt} ticks={ticks} allocating_ticks={allocating} allocations={allocations} bytes={bytes}"
        );
    }
}

#[test]
#[ignore = "manual: exploratory release stage timing, not a formal measurement"]
fn continuation_stage_profile() {
    use crate::kernel::performance_profile::{measure, stage_names};
    for (scale, dt) in [(10_000, 16), (100_000, 33)] {
        let mut sample = changing_world(scale, dt);
        let tick = TickInput::new(u64::from(dt));
        let run = |sample: &mut LaneChange, n: usize, label: &str| {
            let mut sum = [0u128; 11];
            for _ in 0..n {
                let ((), nanos) = measure(|| {
                    sample.world.step_with_route_handoffs(tick, &[]).unwrap();
                });
                for (s, v) in sum.iter_mut().zip(nanos) {
                    *s += v;
                }
            }
            let line: Vec<_> = stage_names()
                .iter()
                .zip(sum)
                .map(|(name, v)| format!("{name}={:.3}", v as f64 / n as f64 / 1e6))
                .collect();
            println!("scale={scale} {label} ms/tick {}", line.join(" "));
        };
        run(&mut sample, 100, "off");
        until_granted(&mut sample, tick);
        run(&mut sample, 100, "held");
    }
}
