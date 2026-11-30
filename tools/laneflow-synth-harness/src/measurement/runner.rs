use std::{
    fs,
    num::NonZeroU32,
    path::Path,
    time::{Duration, Instant},
};

use bevy_app::App;
use bevy_ecs::{resource::Resource, schedule::IntoScheduleConfigs, world::World};
use bevy_time::Time;
use bevy_transform::components::Transform;
use laneflow_bevy::{
    LaneFlowFixed, LaneFlowFixedSet, LaneFlowPlugin, LaneFlowSession, LaneFlowSessionConfig,
};
use laneflow_runtime::{ExecutionConfig, TickInput};
use laneflow_spatial::{FramePlacementToken, SpatialSession};
use laneflow_synth_generator::{Bundle, Case, verify_directory};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{Error, Plan, failure, install::Sample, require, write_json};

use super::{
    driver::Driver,
    frames::{self, FrameInput},
    load,
    presentation::Presentation,
    resources::{self, Allocation, AllocationStart},
};

#[derive(Serialize)]
struct TickSample {
    frame: u64,
    tick: u64,
    observation: bool,
    core_ns: u64,
    lifecycle_ns: u64,
    lifecycle_commands: usize,
    core_allocation: Option<Allocation>,
    lifecycle_allocation: Option<Allocation>,
    /// lifecycle 区间分段（#1233 对象 a）：command_execution + harness_other
    /// 与 lifecycle_ns 守恒，residual 显式列示（本实现为 0）。
    lifecycle_segments: Value,
    traffic_active_before_step: u32,
    /// W2 逐拍缺页差值（§7.2），在计时区间外读取；`null` 为不可用。Bevy 路径按帧
    /// 记录在 [`FrameSample`]，这里不输出该字段。
    #[serde(skip_serializing_if = "Option::is_none")]
    page_faults: Option<Option<u64>>,
}

#[derive(Serialize)]
struct FrameSample {
    input: FrameInput,
    final_tick: u64,
    steps: u32,
    backlog_ns: u64,
    limit_reached: bool,
    lifecycle_commands: usize,
    selected: usize,
    sourced: usize,
    applied: usize,
    spatial_adapter_ns: u64,
    integrated_ns: u64,
    group: &'static str,
    population: [u32; 3],
    /// 逐帧缺页差值（§7.2），在计时区间外读取；`null` 为不可用或关闭采样。
    page_faults: Option<u64>,
}

#[derive(Resource)]
struct Timing {
    frame: u64,
    warm: u64,
    started: Instant,
    allocation: AllocationStart,
    lifecycle_ns: u64,
    lifecycle_allocation: Option<Allocation>,
    lifecycle_commands: usize,
    /// 生命周期命令循环累计纳秒（#1233 对象 a）：含 runtime 调用与 harness 记账。
    lifecycle_command_ns: u64,
    /// runtime 命令 API 调用累计纳秒（#1233 F3）：命令循环内实际 runtime 调用。
    runtime_command_ns: u64,
    /// checkpoint 校验累计纳秒（validate_population + state_digest + oracle 对比）。
    lifecycle_validation_ns: u64,
    active_before: u32,
    ticks: Vec<TickSample>,
}

fn lifecycle(ecs: &mut World) {
    ecs.resource_scope(|ecs, mut driver: bevy_ecs::world::Mut<Driver>| {
        let before = driver.lifecycle_commands;
        let command_before = driver.lifecycle_command_ns;
        let runtime_before = driver.runtime_command_ns;
        let allocation = resources::start();
        let started = Instant::now();
        driver
            .lifecycle(ecs)
            .unwrap_or_else(|e| std::panic::panic_any(e));
        let elapsed = nanos(started);
        let allocation = resources::finish(allocation);
        let mut timing = ecs.resource_mut::<Timing>();
        timing.lifecycle_ns = elapsed;
        timing.lifecycle_command_ns = driver.lifecycle_command_ns - command_before;
        timing.runtime_command_ns = driver.runtime_command_ns - runtime_before;
        timing.lifecycle_allocation = allocation;
        timing.lifecycle_commands = driver.lifecycle_commands - before;
        timing.active_before = driver.counts[0];
    });
}

fn begin_step(ecs: &mut World) {
    let mut timing = ecs.resource_mut::<Timing>();
    timing.allocation = resources::start();
    timing.started = Instant::now();
}

fn end_step(ecs: &mut World) {
    let elapsed = nanos(ecs.resource::<Timing>().started);
    let allocation = resources::finish(ecs.resource::<Timing>().allocation);
    let session = ecs.resource::<LaneFlowSession>();
    if let Some(error) = session.last_error() {
        std::panic::panic_any(failure("Runtime step", error));
    }
    let tick = session.world().tick_index();
    let mut timing = ecs.resource_mut::<Timing>();
    // 按执行者互斥划分（#1233 F3）：runtime 命令 API 调用 / harness 命令
    // 记账（回执、断言、映射）/ 命令循环外 harness 其他。
    let runtime_command_ns = timing.runtime_command_ns;
    let harness_command_ns = timing
        .lifecycle_command_ns
        .saturating_sub(runtime_command_ns);
    let harness_other_ns = timing
        .lifecycle_ns
        .saturating_sub(timing.lifecycle_command_ns);
    let residual_ns = timing
        .lifecycle_ns
        .saturating_sub(runtime_command_ns)
        .saturating_sub(harness_command_ns)
        .saturating_sub(harness_other_ns);
    let lifecycle_segments = json!({
        "lifecycle_ns": timing.lifecycle_ns,
        "runtime_command_ns": runtime_command_ns,
        "harness_command_bookkeeping_ns": harness_command_ns,
        "harness_other_ns": harness_other_ns,
        "validation_ns": timing.lifecycle_validation_ns,
        "residual_ns": residual_ns,
        "conserved": runtime_command_ns
            + harness_command_ns
            + harness_other_ns
            + residual_ns
            == timing.lifecycle_ns,
    });
    let row = TickSample {
        frame: timing.frame,
        tick,
        observation: tick > timing.warm,
        core_ns: elapsed,
        lifecycle_ns: timing.lifecycle_ns,
        lifecycle_commands: timing.lifecycle_commands,
        core_allocation: allocation,
        lifecycle_allocation: timing.lifecycle_allocation,
        lifecycle_segments,
        traffic_active_before_step: timing.active_before,
        page_faults: None,
    };
    timing.ticks.push(row);
}

fn observe(ecs: &mut World) {
    ecs.resource_scope(|ecs, mut driver: bevy_ecs::world::Mut<Driver>| {
        let session = ecs.resource::<LaneFlowSession>();
        driver
            .observe(session.world(), session.frame_step_results().last())
            .unwrap_or_else(|e| std::panic::panic_any(e));
    });
}

fn nanos(start: Instant) -> u64 {
    start.elapsed().as_nanos() as u64
}

pub(super) fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// 单个完整窗口的运行配置；三项都参与运行身份。
#[derive(Clone, Copy, Debug)]
pub struct RunConfig {
    /// 表现比例。
    pub percent: u8,
    /// 轮号（1–3）。
    pub round: u8,
    /// 逐段负载采样开关（lf-synth-measurement.md §7.3）。
    pub load_sampling: bool,
}

/// 在新进程中执行一次完整窗口；oracle 必须来自同输入的独立语义运行。
///
/// # Errors
/// 输入、比例、提交、oracle 身份不符，输出已存在，I/O，安装、步进、表现或语义对照
/// 失败时返回错误。失败保留不完整回执；诊断构建的耗时不进入 latency 汇总。
pub fn run(
    input: &Path,
    oracle: &Path,
    implementation: &str,
    environment: &Path,
    config: RunConfig,
    output: &Path,
) -> Result<Value, Error> {
    let RunConfig {
        percent,
        round,
        load_sampling,
    } = config;
    require(
        implementation.len() == 40
            && implementation
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && (1..=3).contains(&round),
        || "提交或轮次非法".into(),
    )?;
    fs::create_dir(output)?;
    let mut status = json!({"format":"lf-synth-measurement-1","complete":false,"implementation_commit":implementation,
        "instrumented":cfg!(feature="allocation"),"round":round,"presentation_percent":percent,
        "load_sampling":load_sampling});
    write_json(&output.join("report.json"), &status)?;
    let result = std::panic::catch_unwind(|| {
        run_inner(input, oracle, implementation, environment, config, output)
    })
    .unwrap_or_else(|panic| {
        let message = if let Some(e) = panic.downcast_ref::<Error>() {
            e.to_string()
        } else if let Some(e) = panic.downcast_ref::<String>() {
            e.clone()
        } else if let Some(e) = panic.downcast_ref::<&str>() {
            e.to_string()
        } else {
            "测量进程发生未分类 panic".into()
        };
        Err(Error::Invalid(message))
    });
    match result {
        Ok(mut report) => {
            // 退出前最后一次自报：供矩阵核对“自报驻留峰值不小于父进程采样峰值”。
            report["final_process"] = resources::process()?;
            write_json(&output.join("report.json"), &report)?;
            Ok(report)
        }
        Err(error) => {
            status["error"] = json!(error.to_string());
            write_json(&output.join("report.json"), &status)?;
            Err(error)
        }
    }
}

fn checkpoint(
    world: &laneflow_runtime::TrafficWorld,
    driver: &Driver,
    oracle: &Value,
) -> Result<(Value, u64), Error> {
    let started = Instant::now();
    driver.validate_population(world)?;
    let tick = world.tick_index();
    let snapshot = world
        .capture_snapshot()
        .map_err(|e| failure("snapshot", e))?;
    let digest = laneflow_runtime::deterministic_state_digest(&snapshot)
        .map_err(|e| failure("state digest", e))?;
    let digest: String = digest
        .as_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let expected = oracle["checkpoints"]
        .as_array()
        .and_then(|a| a.iter().find(|c| c["tick"] == tick))
        .ok_or_else(|| failure("oracle 缺少检查点", tick))?;
    require(expected["state_digest"] == digest, || {
        format!("状态与 oracle 不同 tick={tick}")
    })?;
    let public_digest = crate::public_state_digest(world)?;
    require(expected["public_state_digest"] == public_digest, || {
        format!("公开状态与 oracle 不同 tick={tick}")
    })?;
    Ok((
        json!({"tick":tick,"time_ms":world.time_ms(),"state_digest":digest,"oracle_equal":true,
        "public_state_digest":public_digest,
        "command_cursor":world.command_cursor(),"population":driver.counts}),
        nanos(started),
    ))
}

// oracle 预检（#1170 测量入口，#1219）：完成标记、有序事件、输入身份与实现提交
// 必须同时相符；实现提交不等值（含只改 oracle 的 `implementation_commit`）必须
// 拒绝，防止换实现静默复用旧 oracle。
fn check_oracle(oracle: &Value, input_manifest: &Value, implementation: &str) -> Result<(), Error> {
    require(
        oracle["complete"] == true
            && oracle["input_manifest"] == *input_manifest
            && oracle["ordered_events_digest"].is_string()
            && oracle["implementation_commit"] == implementation,
        || "oracle 未完成、缺少事件、实现提交或输入身份不符".into(),
    )?;
    // 正式测量只消费当前验收语义下产生、减速样本已全部归因的 oracle；旧语义
    // 证据不转标复用。
    crate::ensure_semantic_receipt(oracle)
}

fn run_inner(
    input: &Path,
    oracle_path: &Path,
    implementation: &str,
    environment: &Path,
    config: RunConfig,
    output: &Path,
) -> Result<Value, Error> {
    let RunConfig {
        percent,
        round,
        load_sampling,
    } = config;
    let bundle = verify_directory(input)?;
    let plan = Plan::read(&bundle)?;
    let case = plan.identity.case.clone();
    require(
        match case {
            Case::W2 => percent == 0,
            Case::W4 => {
                percent
                    == if plan.identity.scale == 10_000 {
                        100
                    } else {
                        10
                    }
            }
            _ => [1, 10, 50, 100].contains(&percent),
        },
        || "表现比例不符合 workload".into(),
    )?;
    let oracle: Value = serde_json::from_slice(&fs::read(oracle_path.join("report.json"))?)?;
    check_oracle(
        &oracle,
        &serde_json::to_value(bundle.manifest())?,
        implementation,
    )?;
    // 测量前环境记录由矩阵在启动子进程前生成；这里只核对并以摘要引用。
    let environment_record_sha256 = crate::host::verify_record(environment, implementation)?;
    let inputs = frames::inputs(&plan);
    let sample = Sample::new(&bundle, ExecutionConfig::new(NonZeroU32::MIN))?;
    let selected = presentation_selection(&bundle, &sample, percent)?;
    let inputs_bytes = serde_json::to_vec(&inputs)?;
    let selected_bytes = serde_json::to_vec(&selected)?;
    fs::write(output.join("frame-inputs.json"), &inputs_bytes)?;
    fs::write(output.join("selection.json"), &selected_bytes)?;
    let binary = std::env::current_exe()?;
    let manifest = json!({"implementation_commit":implementation,"binary":binary,"binary_sha256":hash(&fs::read(&binary)?),
        "input_manifest":bundle.manifest(),"outer_frame_sha256":hash(&inputs_bytes),"selection_sha256":hash(&selected_bytes),
        "round":round,"presentation_percent":percent,"instrumented":cfg!(feature="allocation"),
        "load_sampling":load_sampling,"fixed_delta_ms":plan.identity.fixed_delta_ms,"max_catch_up_steps":2,"workers":1,
        "timing":"continuous_frame; Core brackets Bevy Step set including scheduler boundary; snapshots/files/sorting between frames",
        "observation_extra_full_population_audit_inside_frame":false,"environment_record_sha256":environment_record_sha256,
        "oracle_report_sha256":hash(&fs::read(oracle_path.join("report.json"))?)});
    write_json(&output.join("manifest.json"), &manifest)?;
    drop(bundle);
    let mut driver = Driver::new(&sample, &plan)?;
    driver.observe(&sample.world, None)?;
    let mut lifecycle_validation_ns = 0_u64;
    let (first_checkpoint, first_ns) = checkpoint(&sample.world, &driver, &oracle)?;
    lifecycle_validation_ns += first_ns;
    let mut checkpoints = vec![first_checkpoint];
    let mut memory = vec![
        json!({"phase":"installed","process":resources::process()?,"runtime":resources::runtime(&sample.world)}),
    ];
    let total = plan.warm_up_ticks + plan.observation_ticks;
    // §7.3：W1–W3 在预热与观测分界处强制分段，W4 不强制；W2 以拍为位置。
    let mut load = load::Sampler::new(
        load_sampling,
        case != Case::W4,
        if case == Case::W2 { "tick" } else { "frame" },
    )?;
    let (ticks, frames, driver, load_end) = if case == Case::W2 {
        let mut world = sample.world;
        let mut ticks = Vec::with_capacity(total as usize);
        for tick in 1..=total {
            load.before(tick, tick > plan.warm_up_ticks);
            let faults_before = load.page_faults();
            let allocation = resources::start();
            let started = Instant::now();
            let result = world
                .step(TickInput::new(u64::from(plan.identity.fixed_delta_ms)))
                .map_err(|e| failure("Runtime-only step", e))?;
            let elapsed = nanos(started);
            let allocation = resources::finish(allocation);
            let faults_after = load.page_faults();
            driver.observe(&world, Some(&result))?;
            ticks.push(TickSample {
                frame: tick - 1,
                tick,
                observation: tick > plan.warm_up_ticks,
                core_ns: elapsed,
                lifecycle_ns: 0,
                lifecycle_commands: 0,
                core_allocation: allocation,
                lifecycle_allocation: None,
                lifecycle_segments: json!({"lifecycle_ns":0,"runtime_command_ns":0,
                    "harness_command_bookkeeping_ns":0,"harness_other_ns":0,
                    "validation_ns":0,"residual_ns":0,"conserved":true}),
                traffic_active_before_step: driver.counts[0],
                page_faults: Some(page_fault_delta(faults_before, faults_after)),
            });
            if is_checkpoint(&plan, tick) {
                let (checkpoint, validation_ns) = checkpoint(&world, &driver, &oracle)?;
                lifecycle_validation_ns += validation_ns;
                checkpoints.push(checkpoint);
                memory.push(json!({"tick":tick,"process":resources::process()?,"runtime":resources::runtime(&world)}));
                save_partial(output, &ticks, &[], &checkpoints)?;
                eprintln!("W2 tick={tick}/{total}");
            }
        }
        (ticks, Vec::new(), driver, total + 1)
    } else {
        let mut app = create_app(sample, &plan, selected, driver)?;
        let mut frames = Vec::with_capacity(inputs.len());
        let load_end = inputs.len() as u64;
        for input in inputs {
            app.world_mut()
                .resource_mut::<Time>()
                .advance_by(Duration::from_nanos(input.delta_ns));
            app.world_mut().resource_mut::<Timing>().frame = input.index;
            app.world_mut().resource_mut::<Driver>().lifecycle_commands = 0;
            load.before(input.index, input.observation);
            let faults_before = load.page_faults();
            let started = Instant::now();
            app.update();
            let presentation_started = Instant::now();
            let application = app.world_mut().resource_scope(
                |ecs, mut presentation: bevy_ecs::world::Mut<Presentation>| {
                    presentation.apply(ecs, FramePlacementToken::new(input.index + 1))
                },
            )?;
            let spatial_adapter_ns = nanos(presentation_started);
            let integrated_ns = nanos(started);
            let faults_after = load.page_faults();
            let ecs = app.world();
            let session = ecs.resource::<LaneFlowSession>();
            if let Some(error) = session.last_error() {
                return Err(failure("frame", error));
            }
            let report = session.frame_report();
            let driver = ecs.resource::<Driver>();
            let group = group(
                &input,
                report.steps_run(),
                report.catch_up_limit_reached(),
                driver.lifecycle_commands,
            );
            frames.push(FrameSample {
                input,
                final_tick: session.world().tick_index(),
                steps: report.steps_run(),
                backlog_ns: report.backlog().as_nanos() as u64,
                limit_reached: report.catch_up_limit_reached(),
                lifecycle_commands: driver.lifecycle_commands,
                selected: ecs.resource::<Presentation>().selected.len(),
                sourced: application.sourced,
                applied: application.applied,
                spatial_adapter_ns,
                integrated_ns,
                group,
                population: driver.counts,
                page_faults: page_fault_delta(faults_before, faults_after),
            });
            if input.boundary || input.burst.is_some() {
                let tick = session.world().tick_index();
                require(
                    report.backlog() == Duration::ZERO
                        && tick <= total
                        && session.world().time_ms()
                            == tick * u64::from(plan.identity.fixed_delta_ms),
                    || "边界时刻/backlog 不符".into(),
                )?;
                let (checkpoint, validation_ns) = checkpoint(session.world(), driver, &oracle)?;
                lifecycle_validation_ns += validation_ns;
                checkpoints.push(checkpoint);
                memory.push(json!({"tick":tick,"process":resources::process()?,"runtime":resources::runtime(session.world()),
                    "presentation":ecs.resource::<Presentation>().resources()}));
                save_partial(
                    output,
                    &ecs.resource::<Timing>().ticks,
                    &frames,
                    &checkpoints,
                )?;
                eprintln!("{case:?} {percent}% tick={tick}/{total}");
            }
        }
        let ticks = app.world_mut().remove_resource::<Timing>().unwrap().ticks;
        let driver = app.world_mut().remove_resource::<Driver>().unwrap();
        (ticks, frames, driver, load_end)
    };
    // round 判定只读负载记录（§7.4）；记录随每轮输出并列入文件摘要清单。
    let (load_record, load_summary) = load.finish(load_end);
    write_json(&output.join("load.json"), &load_record)?;
    require(
        ticks.len() as u64 == total
            && ticks
                .iter()
                .enumerate()
                .all(|(i, t)| t.tick == i as u64 + 1),
        || "Tick 数目或次序不符".into(),
    )?;
    driver.events.write(&output.join("events.bin"))?;
    require(
        fs::read(output.join("events.bin"))? == fs::read(oracle_path.join("events.bin"))?,
        || "有序事件与独立 oracle 不同".into(),
    )?;
    if matches!(case, Case::W3 | Case::W4) {
        fs::write(output.join("commands.bin"), &driver.receipts)?;
        require(
            driver.receipts == fs::read(oracle_path.join("commands.bin"))?,
            || "命令回执与独立 oracle 不同".into(),
        )?;
        let expected: Value = serde_json::from_slice(&fs::read(oracle_path.join("batches.json"))?)?;
        require(
            expected["batches"]
                .as_array()
                .is_some_and(|v| v.len() == driver.batches.len()),
            || "命令批次数不同".into(),
        )?;
        for (actual, expected) in driver
            .batches
            .iter()
            .zip(expected["batches"].as_array().unwrap())
        {
            for key in [
                "boundary",
                "command_count",
                "first_receipt",
                "input_digest",
                "cursor_before",
                "cursor_after",
            ] {
                require(actual[key] == expected[key], || {
                    format!("命令批次 {key} 不同")
                })?;
            }
        }
    }
    write_json(&output.join("batches.json"), &json!(driver.batches))?;
    write_json(&output.join("resources.json"), &json!(memory))?;
    save_partial(output, &ticks, &frames, &checkpoints)?;
    let statistics = statistics(&ticks, &frames, case);
    let files=["ticks.json","frames.json","events.bin","checkpoints.json","resources.json","batches.json","load.json"]
        .into_iter().map(|name| Ok((name.to_owned(),json!({"sha256":hash(&fs::read(output.join(name))?),"bytes":fs::metadata(output.join(name))?.len()}))))
        .collect::<Result<serde_json::Map<_,_>,Error>>()?;
    // lifecycle 区间分段汇总（#1233 对象 a/F3）：runtime 命令 API +
    // harness 命令记账 + harness 其他 + residual 与 lifecycle_ns 守恒；
    // validation 为 checkpoint 校验独立计时（不属于 lifecycle 区间）。
    let lifecycle_segments = {
        let mut lifecycle_ns = 0_u64;
        let mut runtime_command_ns = 0_u64;
        let mut harness_command_ns = 0_u64;
        let mut harness_other_ns = 0_u64;
        let mut residual_ns = 0_u64;
        let mut validation_ns = 0_u64;
        for tick in &ticks {
            lifecycle_ns += tick.lifecycle_ns;
            runtime_command_ns += tick.lifecycle_segments["runtime_command_ns"]
                .as_u64()
                .unwrap_or(0);
            harness_command_ns += tick.lifecycle_segments["harness_command_bookkeeping_ns"]
                .as_u64()
                .unwrap_or(0);
            harness_other_ns += tick.lifecycle_segments["harness_other_ns"]
                .as_u64()
                .unwrap_or(0);
            residual_ns += tick.lifecycle_segments["residual_ns"].as_u64().unwrap_or(0);
            validation_ns += tick.lifecycle_segments["validation_ns"]
                .as_u64()
                .unwrap_or(0);
        }
        json!({
            "lifecycle_ns": lifecycle_ns,
            "runtime_command_ns": runtime_command_ns,
            "harness_command_bookkeeping_ns": harness_command_ns,
            "harness_other_ns": harness_other_ns,
            "validation_ns": validation_ns,
            "residual_ns": residual_ns,
            "conserved": runtime_command_ns
                + harness_command_ns
                + harness_other_ns
                + residual_ns
                == lifecycle_ns,
        })
    };
    Ok(
        json!({"format":"lf-synth-measurement-1","complete":true,"implementation_commit":implementation,
        "instrumented":cfg!(feature="allocation"),"round":round,"presentation_percent":percent,"identity":plan.identity,
        "scope":"research_measurement_product_TBD_uncertified","manifest":manifest,
        "warm_up_ticks":plan.warm_up_ticks,"observation_ticks":plan.observation_ticks,"statistics":statistics,
        "ordered_events_equal":true,"ordered_events_digest":driver.events.digest(),"command_receipts_equal":true,
        "caller_commands":driver.command_count,"blocked_commands":driver.blocked_count,"checkpoints":checkpoints,
        "lifecycle_validation_ns":lifecycle_validation_ns,
        "lifecycle_segments":lifecycle_segments,
        "load":load_summary,
        "completion_records":driver.completion_records,"arrival_records":driver.arrival_records,"files":files}),
    )
}

fn page_fault_delta(before: Option<u64>, after: Option<u64>) -> Option<u64> {
    after
        .zip(before)
        .and_then(|(after, before)| after.checked_sub(before))
}

fn is_checkpoint(plan: &Plan, tick: u64) -> bool {
    [
        plan.warm_up_ticks,
        plan.warm_up_ticks + 1_024,
        plan.warm_up_ticks + 2_048,
        plan.warm_up_ticks + 4_096,
        plan.warm_up_ticks + plan.observation_ticks,
    ]
    .contains(&tick)
}

fn group(input: &FrameInput, steps: u32, limit: bool, commands: usize) -> &'static str {
    if input.burst.is_some() {
        "synchronized_burst"
    } else if input.boundary {
        "boundary"
    } else if commands > 0 {
        "lifecycle_burst"
    } else if steps >= 2 || limit {
        "catch_up"
    } else if steps == 0 {
        "ordinary_zero_tick"
    } else {
        "ordinary_one_tick"
    }
}

fn save_partial(
    output: &Path,
    ticks: &[TickSample],
    frames: &[FrameSample],
    checkpoints: &[Value],
) -> Result<(), Error> {
    write_json(&output.join("ticks.json"), &json!(ticks))?;
    write_json(&output.join("frames.json"), &json!(frames))?;
    write_json(&output.join("checkpoints.json"), &json!(checkpoints))
}

fn statistics(ticks: &[TickSample], frames: &[FrameSample], case: Case) -> Value {
    if cfg!(feature = "allocation") {
        let aggregate = |lifecycle: bool| {
            let mut sum = Allocation::default();
            for tick in ticks.iter().filter(|t| t.observation) {
                if let Some(a) = if lifecycle {
                    tick.lifecycle_allocation
                } else {
                    tick.core_allocation
                } {
                    sum.allocations += a.allocations;
                    sum.reallocations += a.reallocations;
                    sum.deallocations += a.deallocations;
                    sum.bytes_allocated += a.bytes_allocated;
                    sum.bytes_deallocated += a.bytes_deallocated;
                    sum.bytes_reallocated += a.bytes_reallocated;
                }
            }
            sum
        };
        return json!({"latency_excluded":true,"core_allocations":aggregate(false),"lifecycle_allocations":aggregate(true)});
    }
    if case == Case::W4 {
        let raw: Vec<_> = frames
            .iter()
            .filter(|f| f.input.observation)
            .map(|f| {
                json!({"burst":f.input.burst,
            "core_ns":ticks.iter().find(|t|t.frame==f.input.index).unwrap().core_ns,
            "spatial_adapter_ns":f.spatial_adapter_ns,"integrated_ns":f.integrated_ns})
            })
            .collect();
        let mut max = serde_json::Map::new();
        for key in ["core_ns", "spatial_adapter_ns", "integrated_ns"] {
            max.insert(
                key.into(),
                json!(raw.iter().map(|r| r[key].as_u64().unwrap()).max()),
            );
        }
        return json!({"raw":raw,"burst_max":max});
    }
    let mut groups = serde_json::Map::new();
    for group in [
        "ordinary_zero_tick",
        "ordinary_one_tick",
        "catch_up",
        "lifecycle_burst",
        "boundary",
    ] {
        let rows: Vec<_> = frames
            .iter()
            .filter(|f| f.input.observation && f.group == group)
            .collect();
        if !rows.is_empty() {
            groups.insert(group.into(),json!({"spatial_adapter":frames::distribution(rows.iter().map(|f|f.spatial_adapter_ns)),
            "integrated":frames::distribution(rows.iter().map(|f|f.integrated_ns))}));
        }
    }
    json!({"core":frames::distribution(ticks.iter().filter(|t|t.observation).map(|t|t.core_ns)),"frame_groups":groups})
}

fn create_app(
    sample: Sample,
    plan: &Plan,
    selected: Vec<usize>,
    mut driver: Driver,
) -> Result<App, Error> {
    let total = plan.warm_up_ticks + plan.observation_ticks;
    if sample.state.identity.lane_change().is_some() {
        driver.handoff_state = Some(sample.state);
    }
    let spatial = SpatialSession::bind(sample.world.revision())
        .map_err(|e| failure("Spatial bind", e))?
        .ok_or_else(|| failure("Spatial", "missing component"))?;
    let mut session = LaneFlowSession::new(
        sample.world,
        Some(spatial),
        LaneFlowSessionConfig::new(NonZeroU32::new(2).unwrap()),
    )
    .map_err(|e| failure("Session", e))?;
    let mut app = App::new();
    for &rank in &selected {
        let handle = driver
            .handles
            .get(rank)
            .copied()
            .ok_or_else(|| failure("presentation selection rank", rank))?;
        let entity = app.world_mut().spawn(Transform::IDENTITY).id();
        session
            .bind_vehicle_entity(handle, entity)
            .map_err(|e| failure("initial binding", e))?;
        driver.entities[rank] = Some(entity);
    }
    app.add_plugins(LaneFlowPlugin)
        .insert_resource(Time::<()>::default())
        .insert_resource(session)
        .insert_resource(driver)
        .insert_resource(Presentation::new(selected))
        .insert_resource(Timing {
            frame: 0,
            warm: plan.warm_up_ticks,
            started: Instant::now(),
            allocation: resources::start(),
            lifecycle_ns: 0,
            lifecycle_allocation: None,
            lifecycle_commands: 0,
            lifecycle_command_ns: 0,
            runtime_command_ns: 0,
            lifecycle_validation_ns: 0,
            active_before: 0,
            ticks: Vec::with_capacity(total as usize),
        })
        .add_systems(LaneFlowFixed, lifecycle.in_set(LaneFlowFixedSet::Lifecycle))
        .add_systems(
            LaneFlowFixed,
            begin_step
                .after(LaneFlowFixedSet::Lifecycle)
                .before(LaneFlowFixedSet::Step),
        )
        .add_systems(
            LaneFlowFixed,
            end_step
                .after(LaneFlowFixedSet::Step)
                .before(LaneFlowFixedSet::Observe),
        )
        .add_systems(LaneFlowFixed, observe.in_set(LaneFlowFixedSet::Observe));
    Ok(app)
}

fn presentation_selection(
    bundle: &Bundle,
    sample: &Sample,
    percent: u8,
) -> Result<Vec<usize>, Error> {
    let individuals = bundle
        .manifest()
        .counts
        .get("individuals")
        .copied()
        .ok_or_else(|| failure("manifest population", "missing individuals"))?;
    let expected = individuals as usize;
    require(
        sample.state.vehicles.len() == expected
            && sample.handles.len() == expected
            && sample
                .state
                .vehicles
                .iter()
                .enumerate()
                .all(|(rank, vehicle)| vehicle.logical_rank as usize == rank),
        || "表现选择总体与逻辑车辆目录不符".into(),
    )?;
    Ok(frames::selection(individuals, percent))
}

/// 单独执行零/一/两拍、追赶上限与两 quantum backlog 恢复序列。
///
/// # Errors
/// 输入、安装、调度、表现、独立重放或输出 I/O 失败时返回错误。
pub fn guardrail(input: &Path, output: &Path) -> Result<Value, Error> {
    let bundle = verify_directory(input)?;
    let plan = Plan::read(&bundle)?;
    require(matches!(&plan.identity.case, Case::W1), || {
        "调度 guardrail 使用 W1".into()
    })?;
    fs::create_dir(output)?;
    write_json(&output.join("report.json"), &json!({"complete":false}))?;
    let sample = Sample::new(&bundle, ExecutionConfig::new(NonZeroU32::MIN))?;
    let mut driver = Driver::new(&sample, &plan)?;
    driver.observe(&sample.world, None)?;
    let mut oracle = Sample::new(&bundle, ExecutionConfig::new(NonZeroU32::MIN))?.world;
    let mut oracle_events = super::events::Recorder::new(16, plan.identity.scale);
    oracle_events.record(&oracle, &driver.ranks, &driver.routes, None)?;
    let selected = presentation_selection(&bundle, &sample, 1)?;
    let mut app = create_app(sample, &plan, selected, driver)?;
    let q = u64::from(plan.identity.fixed_delta_ms) * 1_000_000;
    let deltas = [0, q / 2, q / 2, q, 2 * q, 4 * q, 0, q / 2, q / 2];
    let expected_steps = [0, 0, 1, 1, 2, 2, 2, 0, 1];
    let expected_backlog = [0, q / 2, 0, 0, 0, 2 * q, 0, q / 2, 0];
    let mut rows = Vec::new();
    for (index, delta) in deltas.into_iter().enumerate() {
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_nanos(delta));
        app.world_mut().resource_mut::<Timing>().frame = index as u64;
        app.update();
        app.world_mut().resource_scope(
            |ecs, mut presentation: bevy_ecs::world::Mut<Presentation>| {
                presentation.apply(ecs, FramePlacementToken::new(index as u64 + 1))
            },
        )?;
        let session = app.world().resource::<LaneFlowSession>();
        let report = session.frame_report();
        require(
            report.steps_run() == expected_steps[index]
                && report.backlog().as_nanos() == u128::from(expected_backlog[index])
                && report.catch_up_limit_reached() == (index == 5),
            || format!("调度序列不符 frame={index}"),
        )?;
        for _ in 0..report.steps_run() {
            let result = oracle
                .step(TickInput::new(u64::from(plan.identity.fixed_delta_ms)))
                .map_err(|e| failure("guardrail oracle", e))?;
            oracle_events.record(
                &oracle,
                &app.world().resource::<Driver>().ranks,
                &app.world().resource::<Driver>().routes,
                Some(&result),
            )?;
        }
        let actual = crate::burst::state_digest(session.world())?;
        require(actual == crate::burst::state_digest(&oracle)?, || {
            "追赶状态与逐拍重放不同".into()
        })?;
        rows.push(json!({"frame":index,"delta_ns":delta,"steps":report.steps_run(),"tick":session.world().tick_index(),
            "backlog_ns":report.backlog().as_nanos() as u64,"limit_reached":report.catch_up_limit_reached(),"state_digest":actual,"replay_equal":true}));
    }
    let driver = app.world().resource::<Driver>();
    driver.events.write(&output.join("events.bin"))?;
    oracle_events.write(&output.join("oracle-events.bin"))?;
    require(
        fs::read(output.join("events.bin"))? == fs::read(output.join("oracle-events.bin"))?,
        || "追赶丢失中间拍事件".into(),
    )?;
    let report = json!({"format":"lf-synth-scheduler-guardrail-1","complete":true,"identity":plan.identity,
        "scope":"independent_semantic_guardrail_not_latency","rows":rows,"two_quantum_backlog_recovery_frames":1,"ordered_events_equal":true});
    write_json(&output.join("report.json"), &report)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::super::presentation::transform_from_pose;
    use super::*;
    use laneflow_bevy::LaneFlowCommittedPoseBatch;
    use laneflow_synth_generator::{Bundle, Identity, Provenance, generate};

    fn bundle_fixture(case: Case, dt: u32) -> Bundle {
        generate(
            Identity::new(10_000, case, dt).unwrap(),
            Provenance {
                source_commit: "a".repeat(40),
                generator_commit: "b".repeat(40),
            },
        )
        .unwrap()
    }

    fn fixture(case: Case, dt: u32) -> (Sample, Plan) {
        let bundle = bundle_fixture(case, dt);
        (
            Sample::new(&bundle, ExecutionConfig::new(NonZeroU32::MIN)).unwrap(),
            Plan::read(&bundle).unwrap(),
        )
    }

    fn handoff_case() -> Case {
        Case::LaneChange(laneflow_synth_generator::LaneChangeParams {
            clusters: 1,
            changers_per_cluster: 2,
        })
    }

    fn update_after(app: &mut App, millis: u64) {
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_millis(millis));
        app.update();
    }

    fn selected_transform(
        app: &mut App,
        vehicle: laneflow_runtime::VehicleHandle,
        token: u64,
        output: &mut LaneFlowCommittedPoseBatch,
    ) -> Transform {
        app.world_mut().resource_scope(
            |_ecs, mut session: bevy_ecs::world::Mut<LaneFlowSession>| {
                let context = session.consumption_context();
                session
                    .extract_selected_committed_pose_batch(
                        context,
                        &[vehicle],
                        FramePlacementToken::new(token),
                        output,
                    )
                    .unwrap();
            },
        );
        assert_eq!(output.vehicles(), &[vehicle]);
        transform_from_pose(output.batch().records()[0].pose())
    }

    #[test]
    fn bevy_handoff_catch_up_matches_headless_fixed_inputs() {
        let (sample, plan) = fixture(handoff_case(), 16);
        let (mut headless, _) = fixture(handoff_case(), 16);
        let mut driver = Driver::new(&sample, &plan).unwrap();
        driver.observe(&sample.world, None).unwrap();
        let mut app = create_app(sample, &plan, Vec::new(), driver).unwrap();
        // 一帧先走首拍双车竞争，再走第二拍等待车对已提交预约的申请。
        for (millis, steps) in [(8, 0), (24, 2), (16, 1)] {
            update_after(&mut app, millis);
            for _ in 0..steps {
                headless.step(TickInput::new(16)).unwrap();
            }
            let session = app.world().resource::<LaneFlowSession>();
            assert_eq!(session.frame_report().steps_run(), steps);
            assert_eq!(session.world().tick_index(), headless.world.tick_index());
            let digest = |w: &laneflow_runtime::TrafficWorld| {
                laneflow_runtime::deterministic_state_digest(&w.capture_snapshot().unwrap())
                    .unwrap()
            };
            assert_eq!(digest(session.world()), digest(&headless.world));
        }
        let owner = headless.handles[headless.state.identity.scale as usize];
        assert_eq!(
            headless
                .world
                .vehicle_route_handoffs(owner)
                .next()
                .unwrap()
                .acquired_tick,
            1
        );
    }

    #[test]
    fn presentation_selection_binds_every_lane_changer_in_single_and_multiple_clusters() {
        for clusters in [1, 2] {
            let bundle = bundle_fixture(
                Case::LaneChange(laneflow_synth_generator::LaneChangeParams {
                    clusters,
                    changers_per_cluster: 2,
                }),
                16,
            );
            let sample = Sample::new(&bundle, ExecutionConfig::new(NonZeroU32::MIN)).unwrap();
            let plan = Plan::read(&bundle).unwrap();
            let individuals = 10_000 + clusters as usize * 2;
            let selected = presentation_selection(&bundle, &sample, 100).unwrap();
            assert_eq!(selected.len(), individuals);
            for rank in 10_000..individuals {
                assert!(selected.contains(&rank));
            }

            let mut driver = Driver::new(&sample, &plan).unwrap();
            driver.observe(&sample.world, None).unwrap();
            let app = create_app(sample, &plan, selected, driver).unwrap();
            let session = app.world().resource::<LaneFlowSession>();
            let driver = app.world().resource::<Driver>();
            for rank in 10_000..individuals {
                let entity = driver.entities[rank].expect("lane changer binding");
                assert_eq!(session.vehicle_entity(driver.handles[rank]), Some(entity));
            }
        }
    }

    #[test]
    fn presentation_low_percent_applies_selected_lane_changer_through_dynamic_handoff() {
        let bundle = bundle_fixture(
            Case::LaneChange(laneflow_synth_generator::LaneChangeParams {
                clusters: 2,
                changers_per_cluster: 2,
            }),
            33,
        );
        let sample = Sample::new(&bundle, ExecutionConfig::new(NonZeroU32::MIN)).unwrap();
        let plan = Plan::read(&bundle).unwrap();
        let selected = presentation_selection(&bundle, &sample, 1).unwrap();
        assert_eq!(selected.len(), 100);
        let selected_lane_changers = selected
            .iter()
            .copied()
            .filter(|rank| *rank >= 10_000)
            .collect::<Vec<_>>();
        assert_eq!(selected_lane_changers, [10_001]);
        let target_rank = selected_lane_changers[0];
        let background_rank = selected
            .iter()
            .copied()
            .find(|rank| *rank < 10_000)
            .unwrap();
        let mut driver = Driver::new(&sample, &plan).unwrap();
        driver.observe(&sample.world, None).unwrap();
        let target_handle = driver.handles[target_rank];
        let mut app = create_app(sample, &plan, selected, driver).unwrap();
        let target_entity = app.world().resource::<Driver>().entities[target_rank].unwrap();
        let background_entity = app.world().resource::<Driver>().entities[background_rank].unwrap();
        assert!(
            app.world()
                .resource::<Presentation>()
                .selected
                .iter()
                .position(|&rank| rank == background_rank)
                < app
                    .world()
                    .resource::<Presentation>()
                    .selected
                    .iter()
                    .position(|&rank| rank == target_rank)
        );
        let mut saw_front_handoff = false;
        let mut saw_tail_clear = false;
        let mut saw_release = false;
        let mut changed_after_front = false;
        let mut changed_after_tail_clear = false;
        let mut changed_after_release = false;
        let mut first_applied = None;
        let mut last_applied = None;
        let mut expected = LaneFlowCommittedPoseBatch::new();
        for tick in 1..=1_100 {
            update_after(&mut app, 33);
            let application = app
                .world_mut()
                .resource_scope(
                    |ecs, mut presentation: bevy_ecs::world::Mut<Presentation>| {
                        presentation.apply(ecs, FramePlacementToken::new(tick))
                    },
                )
                .unwrap();
            assert_eq!(application.sourced, application.applied);
            assert_eq!(application.applied, 100);
            assert_eq!(application.batches, 2);
            let transform = *app.world().get::<Transform>(target_entity).unwrap();
            assert_eq!(
                transform,
                selected_transform(&mut app, target_handle, 10_000 + tick, &mut expected)
            );
            assert!(
                transform.translation.is_finite()
                    && transform.rotation.is_finite()
                    && transform.scale.is_finite()
            );
            if first_applied.is_none() {
                first_applied = Some(transform);
            }
            last_applied = Some(transform);
            let geometry = app
                .world()
                .resource::<LaneFlowSession>()
                .world()
                .committed_handoff_geometry(target_handle)
                .unwrap();
            if let Some(geometry) = geometry {
                saw_front_handoff |= geometry.front_handed_off;
                saw_tail_clear |= geometry.footprint.sides[0].is_none();
                if geometry.front_handed_off {
                    changed_after_front |= transform != first_applied.unwrap();
                }
                if geometry.footprint.sides[0].is_none() {
                    changed_after_tail_clear |= transform != first_applied.unwrap();
                }
            } else if saw_tail_clear {
                saw_release = true;
                changed_after_release = transform != first_applied.unwrap();
                break;
            }
        }
        assert!(saw_front_handoff);
        assert!(saw_tail_clear);
        assert!(saw_release);
        assert!(changed_after_front);
        assert!(changed_after_tail_clear);
        assert!(changed_after_release);
        let background_before = *app.world().get::<Transform>(background_entity).unwrap();
        app.world_mut()
            .entity_mut(target_entity)
            .remove::<Transform>();
        update_after(&mut app, 33);
        let background_handle = app.world().resource::<Driver>().handles[background_rank];
        let background_expected =
            selected_transform(&mut app, background_handle, 20_000, &mut expected);
        assert_ne!(background_expected, background_before);
        assert!(
            app.world_mut()
                .resource_scope(
                    |ecs, mut presentation: bevy_ecs::world::Mut<Presentation>| {
                        presentation.apply(ecs, FramePlacementToken::new(2_000))
                    },
                )
                .is_err()
        );
        assert_eq!(
            *app.world().get::<Transform>(background_entity).unwrap(),
            background_before
        );
        app.world_mut()
            .entity_mut(target_entity)
            .insert(last_applied.unwrap());
        let retry = app
            .world_mut()
            .resource_scope(
                |ecs, mut presentation: bevy_ecs::world::Mut<Presentation>| {
                    presentation.apply(ecs, FramePlacementToken::new(2_001))
                },
            )
            .unwrap();
        assert_eq!(retry.batches, 2);
        assert_eq!(retry.applied, 100);
        assert_eq!(
            *app.world().get::<Transform>(background_entity).unwrap(),
            background_expected
        );
        let target_expected = selected_transform(&mut app, target_handle, 20_002, &mut expected);
        assert_eq!(
            *app.world().get::<Transform>(target_entity).unwrap(),
            target_expected
        );
    }

    #[test]
    fn bevy_handoff_batch_survives_zero_steps_and_is_consumed_on_failure_or_success() {
        let (sample, _) = fixture(handoff_case(), 16);
        let requests = |w: &laneflow_runtime::TrafficWorld| {
            crate::handoff::requests(w, &sample.state, &sample.handles, &sample.routes).unwrap()
        };
        let mut session = LaneFlowSession::new(
            sample.world,
            None,
            LaneFlowSessionConfig::new(NonZeroU32::new(2).unwrap()),
        )
        .unwrap();
        let request = requests(session.world())[0];
        session.set_next_route_handoffs(vec![request; 2]);
        let mut app = App::new();
        app.add_plugins(LaneFlowPlugin)
            .insert_resource(Time::<()>::default())
            .insert_resource(session);
        update_after(&mut app, 8);
        assert!(
            app.world()
                .resource::<LaneFlowSession>()
                .last_error()
                .is_none()
        );
        update_after(&mut app, 8);
        let session = app.world().resource::<LaneFlowSession>();
        assert!(matches!(
            session.last_error(),
            Some(laneflow_bevy::LaneFlowAdapterError::StepFailed(
                laneflow_runtime::StepError::InvalidHandoffRequest
            ))
        ));
        assert_eq!(session.world().tick_index(), 0);
        // 失败保留模拟时间，下一帧可重试；原先的重复申请已消费。
        update_after(&mut app, 0);
        let mut session = app.world_mut().resource_mut::<LaneFlowSession>();
        assert_eq!(session.world().tick_index(), 1);
        let batch = requests(session.world());
        session.set_next_route_handoffs(batch);
        update_after(&mut app, 32);
        let session = app.world().resource::<LaneFlowSession>();
        assert!(session.last_error().is_none());
        assert_eq!(session.frame_report().steps_run(), 2);
        assert_eq!(
            session
                .world()
                .vehicle_route_handoffs(request.vehicle)
                .next()
                .unwrap()
                .acquired_tick,
            2
        );
    }

    #[test]
    fn actual_bevy_guardrail_keeps_every_intermediate_tick() {
        for dt in [16, 33] {
            let (sample, plan) = fixture(Case::W1, dt);
            let mut driver = Driver::new(&sample, &plan).unwrap();
            driver.observe(&sample.world, None).unwrap();
            let mut app = create_app(sample, &plan, frames::selection(10_000, 1), driver).unwrap();
            let q = u64::from(dt) * 1_000_000;
            for (index, (delta, steps, backlog)) in [
                (0, 0, 0),
                (q / 2, 0, q / 2),
                (q / 2, 1, 0),
                (4 * q, 2, 2 * q),
                (0, 2, 0),
            ]
            .into_iter()
            .enumerate()
            {
                app.world_mut()
                    .resource_mut::<Time>()
                    .advance_by(Duration::from_nanos(delta));
                app.world_mut().resource_mut::<Timing>().frame = index as u64;
                app.update();
                let report = app.world().resource::<LaneFlowSession>().frame_report();
                assert_eq!(
                    (report.steps_run(), report.backlog().as_nanos()),
                    (steps, u128::from(backlog))
                );
                assert_eq!(report.catch_up_limit_reached(), index == 3);
            }
            let ticks = &app.world().resource::<Timing>().ticks;
            assert_eq!(
                ticks.iter().map(|t| t.tick).collect::<Vec<_>>(),
                [1, 2, 3, 4, 5]
            );
            assert_eq!(
                ticks.iter().map(|t| t.frame).collect::<Vec<_>>(),
                [2, 3, 3, 4, 4]
            );
            app.world_mut()
                .resource_scope(|ecs, mut driver: bevy_ecs::world::Mut<Driver>| {
                    assert!(
                        driver
                            .observe(ecs.resource::<LaneFlowSession>().world(), None)
                            .is_err()
                    );
                });
        }
    }

    #[test]
    fn late_missing_transform_keeps_every_earlier_transform_unchanged() {
        let (sample, plan) = fixture(Case::W1, 16);
        let mut driver = Driver::new(&sample, &plan).unwrap();
        driver.observe(&sample.world, None).unwrap();
        let selected = frames::selection(10_000, 1);
        let mut app = create_app(sample, &plan, selected.clone(), driver).unwrap();
        app.world_mut()
            .resource_scope(
                |ecs, mut presentation: bevy_ecs::world::Mut<Presentation>| {
                    presentation.apply(ecs, FramePlacementToken::new(1))
                },
            )
            .unwrap();
        let entities: Vec<_> = selected
            .iter()
            .map(|&r| app.world().resource::<Driver>().entities[r].unwrap())
            .collect();
        let before: Vec<_> = entities
            .iter()
            .map(|&e| *app.world().get::<Transform>(e).unwrap())
            .collect();
        app.world_mut()
            .entity_mut(*entities.last().unwrap())
            .remove::<Transform>();
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_millis(16));
        app.update();
        assert!(
            app.world_mut()
                .resource_scope(|ecs, mut p: bevy_ecs::world::Mut<Presentation>| p
                    .apply(ecs, FramePlacementToken::new(2)))
                .is_err()
        );
        for (&entity, old) in entities[..entities.len() - 1].iter().zip(&before) {
            assert_eq!(*app.world().get::<Transform>(entity).unwrap(), *old);
        }
        app.world_mut()
            .entity_mut(*entities.last().unwrap())
            .insert(Transform::IDENTITY);
        app.world_mut()
            .resource_scope(|ecs, mut p: bevy_ecs::world::Mut<Presentation>| {
                p.apply(ecs, FramePlacementToken::new(3))
            })
            .unwrap();
        assert!(
            entities
                .iter()
                .zip(&before)
                .any(|(&e, old)| app.world().get::<Transform>(e).unwrap() != old)
        );
    }

    #[test]
    fn frame_classification_keeps_overlapping_flags_and_budget_groups_disjoint() {
        let mut input = FrameInput {
            index: 0,
            delta_ns: 1,
            boundary: false,
            observation: true,
            burst: None,
        };
        assert_eq!(group(&input, 0, false, 0), "ordinary_zero_tick");
        assert_eq!(group(&input, 1, false, 0), "ordinary_one_tick");
        assert_eq!(group(&input, 2, true, 0), "catch_up");
        assert_eq!(group(&input, 2, true, 1), "lifecycle_burst");
        input.boundary = true;
        assert_eq!(group(&input, 2, true, 1), "boundary");
        input.burst = Some(0);
        assert_eq!(group(&input, 1, false, 1), "synchronized_burst");
    }

    #[test]
    fn oracle_identity_rejects_only_changed_implementation_commit() {
        let input_manifest = json!({"identity":{"scale":10_000,"case":"W1","fixed_delta_ms":16}});
        let implementation = "c".repeat(40);
        let oracle = json!({"complete":true,"implementation_commit":implementation,
            "semantic_contract":crate::SEMANTIC_CONTRACT,
            "input_manifest":input_manifest,"ordered_events_digest":"a".repeat(64),
            "deceleration_above_profile_count":0,
            "deceleration_above_profile_attribution":{
                "parking_arrival_zero":{"count":0,"max_observed_deceleration_mm_s2":0},
                "route_end_completed":{"count":0,"max_observed_deceleration_mm_s2":0},
                "unattributed":{"count":0,"max_observed_deceleration_mm_s2":0}}});
        check_oracle(&oracle, &input_manifest, &implementation).unwrap();
        // 负测试（#1219）：只改 oracle SHA，其余字段不动，必须拒绝。
        let mut only_sha_changed = oracle.clone();
        only_sha_changed["implementation_commit"] = json!("d".repeat(40));
        assert!(
            check_oracle(&only_sha_changed, &input_manifest, &implementation).is_err(),
            "oracle implementation_commit mismatch must reject"
        );
        for (field, value) in [
            ("complete", json!(false)),
            ("ordered_events_digest", Value::Null),
            ("semantic_contract", Value::Null),
            // #1487 复审：缺少归因证据的旧语义报告不得收录为 oracle。
            ("deceleration_above_profile_attribution", Value::Null),
            (
                "input_manifest",
                json!({"identity":{"scale":100_000,"case":"W1","fixed_delta_ms":16}}),
            ),
        ] {
            let mut changed = oracle.clone();
            changed[field] = value;
            assert!(
                check_oracle(&changed, &input_manifest, &implementation).is_err(),
                "invalid oracle field {field}"
            );
        }
    }

    #[test]
    fn logical_selection_and_entity_survive_despawn_completion_and_typed_replacement() {
        let (sample, mut plan) = fixture(Case::W1, 16);
        let command = |operation: &str, progress| {
            json!({"operation":operation,"logical_rank":0,"route_rank":0,
            "edge_occurrence":1,"progress_mm":progress,"speed_mm_per_s":0})
        };
        plan.scheduled = vec![
            json!({"boundary":0,"commands":[command("despawn",0),command("spawn",5_130_000)]}),
            json!({"boundary":1,"commands":[command("atomic_replace",4_000_000)]}),
        ];
        let mut driver = Driver::new(&sample, &plan).unwrap();
        driver.observe(&sample.world, None).unwrap();
        let selected = frames::selection(10_000, 100);
        let mut app = create_app(sample, &plan, selected.clone(), driver).unwrap();
        let entity = app.world().resource::<Driver>().entities[0].unwrap();
        let first = app.world().resource::<Driver>().handles[0];
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_millis(16));
        app.update();
        let completed = app.world().resource::<Driver>().handles[0];
        assert_ne!(first, completed);
        assert_eq!(app.world().resource::<Driver>().counts[2], 1);
        assert_eq!(
            app.world()
                .resource::<LaneFlowSession>()
                .vehicle_entity(completed),
            Some(entity)
        );
        let application = app
            .world_mut()
            .resource_scope(|ecs, mut p: bevy_ecs::world::Mut<Presentation>| {
                p.apply(ecs, FramePlacementToken::new(1))
            })
            .unwrap();
        assert_eq!(
            application,
            super::super::presentation::ApplyReport {
                sourced: 9_999,
                applied: 9_999,
                batches: 1,
            }
        );
        assert_eq!(app.world().resource::<Presentation>().selected, selected);
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(Duration::from_millis(16));
        app.update();
        let replaced = app.world().resource::<Driver>().handles[0];
        assert_ne!(completed, replaced);
        assert_eq!(
            app.world()
                .resource::<LaneFlowSession>()
                .vehicle_entity(replaced),
            Some(entity)
        );
        let application = app
            .world_mut()
            .resource_scope(|ecs, mut p: bevy_ecs::world::Mut<Presentation>| {
                p.apply(ecs, FramePlacementToken::new(2))
            })
            .unwrap();
        assert_eq!(
            application,
            super::super::presentation::ApplyReport {
                sourced: 10_000,
                applied: 10_000,
                batches: 1,
            }
        );
        assert_eq!(app.world().resource::<Presentation>().selected, selected);
        app.world()
            .resource::<Driver>()
            .validate_population(app.world().resource::<LaneFlowSession>().world())
            .unwrap();
    }
}
