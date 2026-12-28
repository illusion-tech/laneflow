//! 在同一份受检城市路网上逐车展开和实际登记。报告供本地验收使用。
#[cfg(test)]
mod tests;
pub(crate) mod world;

use crate::{
    CheckFault, Error, Result,
    catalog::registration_input,
    config::{Delivery, DirectionProfile, SourceShapeRecovery},
    convert::{
        DEFAULT_FIXED_DELTA_MS,
        arrival::Arrivals,
        inputs::VerifiedInputs,
        population::{PopulationRecord, select_population},
        profiles::VehicleProfiles,
        routes::compiled::{Network, checked_revision},
        topology::{TopologyConvertOptions, convert_network_packages},
    },
    output::{emit::LaneCuts, geom::ReportSource},
    source::recheck_source_revision,
    sumo::{SumoNetwork, SumoTlLogic},
    verify_source,
};
use laneflow_runtime::{
    PolicyPin, RouteRegisterInput, TrafficWorld, WorldConfigInput, WorldPolicySelection,
};
use laneflow_static_contract::RightOfWayPolicySetId;
use laneflow_static_network::SharedNetworkRevision;
use serde::Serialize;
use std::{path::Path, sync::Arc};

/// 验收宿主显式选择的路权策略及步长。默认使用转换器的固定步长。
#[derive(Clone, Copy, Debug)]
pub struct RouteAuditHost {
    /// 已编入受检修订的稳定策略身份。无策略时仅可安装不需要路权策略的路网。
    pub policy: Option<RightOfWayPolicySetId>,
    /// 供世界安装检查信号相位和路权时间的固定步长（毫秒）。
    pub fixed_delta_time_ms: u64,
}

impl Default for RouteAuditHost {
    fn default() -> Self {
        Self {
            policy: None,
            fixed_delta_time_ms: DEFAULT_FIXED_DELTA_MS,
        }
    }
}

/// 固定人口的逐车观察结果。世界安装失败时，仍完成所有静态展开。
#[derive(Debug, Serialize)]
pub struct RouteAudit {
    #[serde(skip_serializing_if = "Option::is_none")]
    source_shape_recovery: Option<SourceShapeRecovery>,
    network_revision: String,
    network_lfca_sha256: String,
    fixed_delta_time_ms: u64,
    policy_id: Option<String>,
    world_install_error: Option<String>,
    selected: usize,
    expanded: usize,
    registered: usize,
    rows: Vec<VehicleAudit>,
}

impl RouteAudit {
    /// 仅在同一受检世界实际登记了每条入选行程时为真。
    #[must_use]
    pub fn all_registered(&self) -> bool {
        self.world_install_error.is_none() && self.registered == self.selected
    }
}

#[derive(Debug, Serialize)]
struct VehicleAudit {
    population_rank: u32,
    vehicle_id: String,
    source_file_ordinal: u8,
    source_vehicle_ordinal: u64,
    expansion: Expansion,
    registration: Registration,
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Expansion {
    Expanded,
    Failed { reason: String },
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Registration {
    NotAttempted,
    InvalidInput { reason: String },
    Rejected { reason: String },
    Registered,
}

/// 核验固定 LuST 输入，按生产来源切点编译完整路网，并按原始人口序位验收每条路线。
///
/// # Errors
///
/// 来源、人口、到达切点或共享路网修订不可用时返回错误。已有修订的单车失败保留在报告中。
pub fn audit_routes(source_dir: &Path, host: RouteAuditHost) -> Result<RouteAudit> {
    audit_routes_with_profile(source_dir, host, DirectionProfile::default())
}

/// 在所选方向档编译的路网上验收固定人口，使用与转换器相同的几何和登记入口。
///
/// # Errors
///
/// 来源、人口、到达切点或共享路网修订不可用时返回错误。
pub fn audit_routes_with_profile(
    source_dir: &Path,
    host: RouteAuditHost,
    direction_profile: DirectionProfile,
) -> Result<RouteAudit> {
    audit_routes_with_geometry(
        source_dir,
        host,
        direction_profile,
        SourceShapeRecovery::Strict,
    )
}

/// 按与可执行转换相同的方向档和来源恢复规则编译，再逐车验收。
///
/// # Errors
///
/// 来源、人口、到达切点或共享路网修订不可用时返回错误。
pub fn audit_routes_with_geometry(
    source_dir: &Path,
    host: RouteAuditHost,
    direction_profile: DirectionProfile,
    source_shape_recovery: SourceShapeRecovery,
) -> Result<RouteAudit> {
    let verified = verify_source(source_dir)?;
    let input = VerifiedInputs::read(
        &verified,
        Delivery::Executable,
        direction_profile,
        source_shape_recovery,
    )?;
    recheck_source_revision(verified.source_dir())?;
    let population =
        select_population(&input.vehicles, input.options.require_lust_population_count)?;
    audit_population(
        &input.network,
        &input.signals,
        &input.profiles,
        &population,
        &input.options,
        input.source,
        host,
    )
}

pub(crate) fn audit_population(
    network: &SumoNetwork,
    signals: &[SumoTlLogic],
    profiles: &VehicleProfiles,
    population: &[PopulationRecord],
    options: &TopologyConvertOptions,
    source: ReportSource,
    host: RouteAuditHost,
) -> Result<RouteAudit> {
    // 类别和对象取自没有取得路网的原因。原因没有登记类别时，归入审计自身的类别。
    let unavailable = |err: Error| {
        let error = CheckFault::AuditNetworkUnavailable.because(format!(
            "no checked network for {} selected vehicles; expansion and registration not attempted: {err}",
            population.len()
        ));
        match err.rejection() {
            (crate::RejectionCode::Unclassified, _) => error,
            (code, subjects) => error.rejected(code, subjects),
        }
    };
    let arrivals = Arrivals::from_population(network, population).map_err(unavailable)?;
    let (topology, _, cuts) = convert_network_packages(
        network,
        signals,
        profiles.rows(),
        options,
        source,
        &arrivals,
    )
    .map_err(unavailable)?;
    let revision = checked_revision(&topology.network_lfca).map_err(unavailable)?;
    let profiles =
        crate::convert::routes::compiled::checked_profiles(&revision, &topology.profiles_lfps)
            .map_err(unavailable)?;
    let mut report = audit_revision(
        network, population, &arrivals, &cuts, &revision, &profiles, host,
    )?;
    report.source_shape_recovery = options
        .source_shape_recovery
        .enabled(options.emit_infeasibility_report);
    Ok(report)
}

fn audit_revision(
    network: &SumoNetwork,
    population: &[PopulationRecord],
    arrivals: &Arrivals,
    cuts: &LaneCuts,
    revision: &Arc<SharedNetworkRevision>,
    profiles: &laneflow_static_network::ResolvedVehicleProfiles,
    host: RouteAuditHost,
) -> Result<RouteAudit> {
    let routes = Network::new(revision, network, cuts)?;
    let policy = host
        .policy
        .map_or(WorldPolicySelection::NotRequired, |policy| {
            WorldPolicySelection::Pinned(PolicyPin { policy })
        });
    let mut world = world::install(
        revision,
        profiles.profile_set().clone(),
        policy,
        WorldConfigInput {
            vehicle_capacity: 0,
            route_capacity: 1,
            // 这是存活路线的计数上限。逐次移除后只包含当前行程的出现。
            route_edge_occurrence_capacity: u64::MAX,
            route_conflict_occurrence_capacity: u64::MAX,
            fixed_delta_time_ms: host.fixed_delta_time_ms,
        },
    );
    let mut rows = Vec::with_capacity(population.len());
    for (record, &position) in population.iter().zip(&arrivals.positions) {
        let (expansion, registration) = match routes.expand_record(profiles, record, position) {
            Err(error) => (
                Expansion::Failed {
                    reason: error.to_string(),
                },
                Registration::NotAttempted,
            ),
            Ok((route, vehicle)) => {
                let input = registration_input(revision, &route, [vehicle.registration()]);
                let registration = register(world.as_mut().ok(), input)?;
                (Expansion::Expanded, registration)
            }
        };
        rows.push(VehicleAudit {
            population_rank: record.population_rank,
            vehicle_id: record.vehicle_id.clone(),
            source_file_ordinal: record.source_file_ordinal,
            source_vehicle_ordinal: record.source_vehicle_ordinal,
            expansion,
            registration,
        });
    }
    Ok(RouteAudit {
        source_shape_recovery: None,
        network_revision: format!("{:x}", revision.network_revision().as_digest()),
        network_lfca_sha256: format!(
            "sha256:{:x}",
            revision.canonical_origin().canonical_artifact_digest()
        ),
        fixed_delta_time_ms: host.fixed_delta_time_ms,
        policy_id: host.policy.map(|policy| policy.to_string()),
        world_install_error: world.err().map(|e| e.to_string()),
        selected: population.len(),
        expanded: rows
            .iter()
            .filter(|r| matches!(r.expansion, Expansion::Expanded))
            .count(),
        registered: rows
            .iter()
            .filter(|r| matches!(r.registration, Registration::Registered))
            .count(),
        rows,
    })
}

fn register(
    world: Option<&mut TrafficWorld>,
    input: Result<RouteRegisterInput>,
) -> Result<Registration> {
    let input = match input {
        Ok(input) => input,
        Err(error) => {
            return Ok(Registration::InvalidInput {
                reason: error.to_string(),
            });
        }
    };
    let Some(world) = world else {
        return Ok(Registration::NotAttempted);
    };
    let handle = match world.register_route(input) {
        Ok(handle) => handle,
        Err(error) => {
            return Ok(Registration::Rejected {
                reason: format!("{error:?}"),
            });
        }
    };
    world.remove_route(handle).map_err(|e| {
        CheckFault::AuditRouteReleaseFailed
            .because(format!("could not release registered route: {e:?}"))
    })?;
    Ok(Registration::Registered)
}
