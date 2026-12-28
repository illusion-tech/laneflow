//! 由拓扑编制复杂路口 catalog 并做交叉校验。

use laneflow_format::{FormatLimits, check_canonical_network_input};
use laneflow_scenario::complex_junction::{
    AUTHORING_NAMESPACE, CATALOG_VERSION, JunctionCatalog, POLICY_KEY, PortalCatalogEntry,
    PortalLaneCatalogEntry, RouteCatalogEntry, SpawnSlotCatalogEntry, VEHICLE_PROFILE_KEY,
    WeightedRouteChoiceCatalogEntry, bind, validate,
};
use laneflow_static_network::{
    SharedNetworkBuildLimits, SharedNetworkBuildOptions, SpatialBuildOption,
    build_shared_network_revision,
};

use crate::Error;
use crate::config::JunctionConfig;
use crate::topology::{Point, TopologyBuild, envelopes_overlap};

/// catalog 槽位总量上限：超出即配置错误，防止畸形配置（路口中心至道路外端距离过大 × 过小
/// pitch/车长）在编译限制介入前产出无界 catalog。
const TOTAL_SPAWN_SLOT_LIMIT: usize = 4_096;
/// 读取让开位置时装入路网的字节上限。
const NETWORK_BYTE_LIMIT: u64 = 2 * 1_024 * 1_024 * 1_024;

pub(crate) fn build_catalog(
    config: &JunctionConfig,
    topology: &TopologyBuild,
    profile_set_id: laneflow_static_contract::ParticipantProfileSetId,
) -> Result<JunctionCatalog, Error> {
    let dimensions = config.profile.dimensions()?;
    let clearance = dimensions.endpoint_clearance_meters();
    let vehicle_length = dimensions.length_meters();
    let mut slots = Vec::new();
    // 已放置槽位的折线采样位置与单位切向；跨边候选槽位逐一与之做有向矩形
    // （前保险杠原点、车长 × 配置车宽的包络）重叠检查，同角环路在分叉/汇合段几何
    // 收敛处靠该贪心过滤保证不重叠，而非依赖恒定进度相位。
    let mut placed: Vec<(Point, Point)> = Vec::new();
    let half_width = dimensions.width_meters() / 2.0;
    let mut portals = Vec::new();
    for portal in &topology.portals {
        let mut lanes = Vec::new();
        for (lane_index, lane) in portal.lanes.iter().enumerate() {
            let curve = &topology.edge(&lane.edge).expect("portal lane edge").curve;
            let length = curve.chord_length();
            // lane 1 的候选从半个间距处起错，提升交错密度；不安全者被过滤。
            let phase = lane_index as f64 * config.geometry.spawn_slot_pitch_meters / 2.0;
            // 候选计数前置上限：派生长度非有限或计数超限都在进入循环前拒绝，
            // 否则 pitch/长度病态组合会让 while 循环不放槽也永不终止。
            let first_progress = clearance + phase;
            let candidates = ((length - clearance - first_progress)
                / config.geometry.spawn_slot_pitch_meters)
                .floor()
                + 1.0;
            if !length.is_finite()
                || !candidates.is_finite()
                || candidates > TOTAL_SPAWN_SLOT_LIMIT as f64
            {
                return Err(Error::Config(format!(
                    "portal {:?} lane {lane_index} loop edge {:?} has a non-finite or excessive \
                     spawn-slot candidate count; adjust arm_length_meters / \
                     spawn_slot_pitch_meters",
                    portal.id, lane.edge
                )));
            }
            let minimum_length = clearance * 2.0 + phase;
            if length < minimum_length {
                return Err(Error::Config(format!(
                    "portal {:?} lane {lane_index} loop edge {:?} is {length} m long; \
                     at least {minimum_length} m is required for one spawn slot",
                    portal.id, lane.edge
                )));
            }
            let mut entry_spawn_slot_id = None;
            let mut local_index = 0_u32;
            let mut candidate_progress = first_progress;
            while candidate_progress <= length - clearance {
                let progress_mm = laneflow_static_contract::millimetres_from_si(candidate_progress)
                    .ok_or_else(|| {
                        Error::Config(format!(
                            "portal {:?} lane {lane_index} spawn progress exceeds the millimetre range",
                            portal.id
                        ))
                    })?;
                // bind 以毫米放置前保险杠，包络采样与目录写出取同一个位置。
                let progress = f64::from(progress_mm) / 1_000.0;
                if progress > length - clearance {
                    break;
                }
                let sample = curve
                    .point_at_chord(progress)
                    .expect("slot progress within chord length");
                let safe = placed
                    .iter()
                    .all(|&other| !envelopes_overlap(sample, other, vehicle_length, half_width));
                if safe {
                    let slot_id = format!("slot-{}-{local_index:03}", lane.edge);
                    entry_spawn_slot_id.get_or_insert_with(|| slot_id.clone());
                    slots.push(SpawnSlotCatalogEntry {
                        slot_id,
                        portal_id: portal.id.to_owned(),
                        lane_index,
                        edge_id: lane.edge.clone(),
                        progress,
                    });
                    placed.push(sample);
                    if slots.len() > TOTAL_SPAWN_SLOT_LIMIT {
                        return Err(Error::Config(format!(
                            "configuration yields more than {TOTAL_SPAWN_SLOT_LIMIT} spawn \
                             slots; reduce arm_length_meters or increase spawn_slot_pitch_meters"
                        )));
                    }
                }
                local_index += 1;
                candidate_progress += config.geometry.spawn_slot_pitch_meters;
            }
            let Some(entry_spawn_slot_id) = entry_spawn_slot_id else {
                return Err(Error::Config(format!(
                    "portal {:?} lane {lane_index} loop edge {:?} has no non-overlapping \
                     spawn slot; increase loop separation or widen the pitch",
                    portal.id, lane.edge
                )));
            };
            lanes.push(PortalLaneCatalogEntry {
                lane_index,
                entry_spawn_slot_id,
                route_choices: lane
                    .choices
                    .iter()
                    .map(|&(route_id, weight)| WeightedRouteChoiceCatalogEntry {
                        route_id: route_id.to_owned(),
                        weight,
                    })
                    .collect(),
            });
        }
        portals.push(PortalCatalogEntry {
            id: portal.id.to_owned(),
            lanes,
        });
    }
    let routes = topology
        .routes
        .iter()
        .map(|route| RouteCatalogEntry {
            route_id: route.id.to_owned(),
            exit_portal_id: route.exit_portal.to_owned(),
            edge_ids: route.edges.clone(),
            focus: route.focus,
        })
        .collect();

    Ok(JunctionCatalog {
        catalog_version: CATALOG_VERSION.to_owned(),
        profile_set_id: format!("{:x}", profile_set_id.as_digest()),
        policy_selection: laneflow_scenario::complex_junction::CatalogPolicySelection::Pinned {
            policy: laneflow_static_contract::RightOfWayPolicySetId::from_untyped(
                laneflow_compiler::derive_canonical_stable_id_v1(
                    laneflow_static_contract::EntityKind::RightOfWayPolicySet,
                    AUTHORING_NAMESPACE,
                    POLICY_KEY,
                )
                .map_err(|error| Error::Catalog(format!("policy identity: {error:?}")))?,
            )
            .to_string(),
        },
        portals,
        routes,
        spawn_slots: slots,
    })
}

/// 去掉车尾还没有让开的槽位，每条车道的入口改为剩下的第一个。
///
/// 路线从环路边开始，没有写明车辆经哪条边驶入。两条环路从同一条边分出时，车尾让开之前无法确定
/// 它与另一条环路上车辆的先后，运行时拒绝在这里生成车辆（`vehicle-following.md` §6.6）。
/// 让开位置由编译器求出，这里从制品读取。
pub(crate) fn drop_uncleared_slots(
    catalogs: &mut [JunctionCatalog],
    lfca: &[u8],
    lfps: &[u8],
) -> Result<(), Error> {
    let network_error = |message| Error::Validation {
        stage: "spawn slot clearance",
        message,
    };
    let input = check_canonical_network_input(lfca, FormatLimits::HARD)
        .map_err(|error| network_error(format!("{error:?}")))?;
    let revision = build_shared_network_revision(
        input,
        SharedNetworkBuildOptions::new(
            SpatialBuildOption::Omit,
            SharedNetworkBuildLimits::new(NETWORK_BYTE_LIMIT, NETWORK_BYTE_LIMIT),
        ),
    )
    .map_err(|error| network_error(format!("{error:?}")))?;
    let profiles =
        laneflow_static_network::CheckedParticipantProfileSet::read(lfps, FormatLimits::HARD)
            .map_err(|e| network_error(e.to_string()))?;
    let traffic = revision.traffic();
    let lengths = traffic.lane_lengths_millimetres();
    for catalog in catalogs {
        let bound = bind(catalog, &revision, &profiles)
            .map_err(|error| Error::Catalog(error.to_string()))?;
        let vehicle_length = bound
            .profiles
            .get(VEHICLE_PROFILE_KEY)
            .and_then(|profile| profiles.get(*profile))
            .ok_or_else(|| Error::Catalog("vehicle profile is not in the set".to_owned()))?
            .length_mm();
        let uncleared = bound
            .spawn_slots
            .iter()
            .filter(|slot| {
                let front = u64::from(slot.progress_mm);
                traffic
                    .diverging_branches()
                    .branches_led_through(slot.edge)
                    .any(|relation| {
                        let before: u64 = relation
                            .leader_branch()
                            .iter()
                            .take_while(|edge| **edge != slot.edge)
                            .map(|edge| u64::from(lengths[edge.index()]))
                            .sum();
                        before + front
                            < u64::from(relation.clearance_millimetres())
                                + u64::from(vehicle_length)
                    })
            })
            .map(|slot| slot.slot_id.as_str())
            .collect::<std::collections::HashSet<_>>();
        catalog
            .spawn_slots
            .retain(|slot| !uncleared.contains(slot.slot_id.as_str()));
        for portal in &mut catalog.portals {
            for lane in &mut portal.lanes {
                let first = catalog
                    .spawn_slots
                    .iter()
                    .find(|slot| slot.portal_id == portal.id && slot.lane_index == lane.lane_index)
                    .ok_or_else(|| {
                        Error::Config(format!(
                            "portal {:?} lane {} has no spawn slot past the point where its loop \
                             clears the other one; increase loop separation or arm_length_meters",
                            portal.id, lane.lane_index
                        ))
                    })?;
                lane.entry_spawn_slot_id.clone_from(&first.slot_id);
            }
        }
        validate(catalog).map_err(|error| Error::Catalog(error.to_string()))?;
    }
    Ok(())
}

pub(crate) fn validate_catalog(
    catalog: &JunctionCatalog,
    topology: &TopologyBuild,
    config: &JunctionConfig,
) -> Result<(), Error> {
    let encoded = toml::to_string(catalog)?;
    let decoded: JunctionCatalog =
        toml::from_str(&encoded).map_err(|error| Error::Catalog(error.to_string()))?;
    if decoded != *catalog {
        return Err(Error::Catalog(
            "TOML round trip changed catalog semantics".to_owned(),
        ));
    }
    validate(catalog).map_err(|error| Error::Catalog(error.to_string()))?;

    let route_by_id = topology
        .routes
        .iter()
        .map(|route| (route.id, route))
        .collect::<std::collections::HashMap<_, _>>();
    let lane_by_key = catalog
        .portals
        .iter()
        .flat_map(|portal| {
            portal
                .lanes
                .iter()
                .map(move |lane| ((portal.id.as_str(), lane.lane_index), lane))
        })
        .collect::<std::collections::HashMap<_, _>>();
    let clearance = config.endpoint_clearance_meters()?;
    for slot in &catalog.spawn_slots {
        let lane = lane_by_key
            .get(&(slot.portal_id.as_str(), slot.lane_index))
            .expect("scenario validate checked portal lane");
        for choice in &lane.route_choices {
            let route = route_by_id
                .get(choice.route_id.as_str())
                .ok_or_else(|| Error::Catalog(format!("unknown route {:?}", choice.route_id)))?;
            if route.edges.first().map(String::as_str) != Some(slot.edge_id.as_str()) {
                return Err(Error::Catalog(format!(
                    "slot {:?} edge_id is not the entry edge of route {:?}",
                    slot.slot_id, choice.route_id
                )));
            }
        }
        // slot progress 闭区间对照 corridor-generator：端点净距内不许有停车位。
        let length = topology.edge_length(&slot.edge_id);
        if !slot.progress.is_finite()
            || slot.progress < clearance
            || slot.progress > length - clearance
        {
            return Err(Error::Catalog(format!(
                "slot {:?} progress {} outside [{clearance}, {}]",
                slot.slot_id,
                slot.progress,
                length - clearance
            )));
        }
    }
    Ok(())
}
