//! 从工作负载清单配对的路线目录准备同修订登记输入。
use crate::{
    CheckFault, Result,
    convert::{
        arrival::{DERIVATION_ID, arrival_key, cut_key, station_mm},
        routes::compiled::{
            can_end_on_external_lane, edge_ordinal, reachable_station, route_vehicle,
        },
    },
    output::{
        digest::{hex_encode, sha256_digest},
        model::{ManifestFileDigest, PopulationTableRecord, Route, RouteWindow},
    },
};
use laneflow_runtime::{RouteHandoffOccurrence, RouteRegisterInput, StableRouteHandoffWindow};
use laneflow_static_contract::{LaneEdgeOrdinal, ParticipantClassOrdinal, VehicleDimensions};
use laneflow_static_network::{RouteStep, SharedNetworkRevision};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
struct Manifest {
    manifest_version: u32,
    counts: ManifestCounts,
    files: BTreeMap<String, ManifestFileDigest>,
}
#[derive(Deserialize)]
struct ManifestCounts {
    routes: usize,
    population_records: usize,
}
#[derive(Deserialize)]
struct Catalog {
    format_version: String,
    profile_set_id: String,
    selection: Selection,
    routes: Vec<Route>,
    records: Vec<PopulationTableRecord>,
}
#[derive(Deserialize)]
struct Selection {
    arrival_derivation_id: String,
    selected_count: usize,
    route_catalog_count: usize,
}

/// 以工作负载清单核对 LFCA、LFPS 与路线目录，返回可传给 `TrafficWorld::register_route` 的输入。
/// 按记录复算来源位置，核对目标片段属于实际终到车道。每种入选车型均须能通过完整机动和横向窗口。
///
/// # Errors
///
/// 清单、目录、版本、摘要或长度不符，引用、类别、路线出现、机动或物理窗口无效时拒绝整份目录。
pub fn read_route_catalog(
    revision: &SharedNetworkRevision,
    lfps: &[u8],
    manifest: &[u8],
    routes: &[u8],
) -> Result<BTreeMap<String, RouteRegisterInput>> {
    let manifest: Manifest = toml::from_slice(manifest)?;
    if manifest.manifest_version != 1 {
        return Err(CheckFault::RouteCatalogInvalid.because(format!(
            "unsupported manifest version {}",
            manifest.manifest_version
        )));
    }
    let origin = revision.canonical_origin();
    let digest = format!(
        "sha256:{}",
        hex_encode(origin.canonical_artifact_digest().as_bytes())
    );
    for (name, length, digest) in [
        (
            "network.lfca",
            origin.canonical_artifact_byte_length().get(),
            digest,
        ),
        ("profiles.lfps", lfps.len() as u64, sha256_digest(lfps)),
        ("routes.toml", routes.len() as u64, sha256_digest(routes)),
    ] {
        if !manifest
            .files
            .get(name)
            .is_some_and(|row| row.bytes == length && row.sha256 == digest)
        {
            return Err(
                CheckFault::RouteCatalogInvalid.because(format!("manifest does not match {name}"))
            );
        }
    }
    let profiles = crate::convert::routes::compiled::checked_profiles(revision, lfps)?;
    let catalog: Catalog = toml::from_slice(routes)?;
    if catalog.profile_set_id != format!("{:x}", profiles.profile_set().id().as_digest()) {
        return Err(CheckFault::RouteCatalogInvalid
            .because("routes.toml and profiles.lfps have different profile set ids"));
    }
    if catalog.format_version != crate::output::model::ROUTES_FORMAT_VERSION {
        return Err(CheckFault::RouteCatalogInvalid.because(format!(
            "unsupported routes.toml version {:?}",
            catalog.format_version
        )));
    }
    if catalog.selection.arrival_derivation_id != DERIVATION_ID {
        return Err(CheckFault::RouteCatalogInvalid.because(format!(
            "unsupported arrival derivation {:?}",
            catalog.selection.arrival_derivation_id
        )));
    }
    let population = catalog.records.len();
    let routes = catalog.routes.len();
    if population != manifest.counts.population_records
        || population != catalog.selection.selected_count
        || routes != manifest.counts.routes
        || routes != catalog.selection.route_catalog_count
    {
        return Err(CheckFault::RouteCatalogInvalid
            .because("manifest, selection and catalog counts do not match"));
    }
    // 同类车型仍可能有不同宽度和前后悬，按路线和车型去重后逐一核对。
    let mut users = BTreeMap::<&str, BTreeMap<&str, _>>::new();
    let mut ids = BTreeSet::new();
    let mut ordinals = BTreeSet::new();
    let terminals: BTreeMap<_, _> = catalog
        .routes
        .iter()
        .map(|route| (route.id.as_str(), route.edge_ids.last()))
        .collect();
    let mut references = BTreeMap::new();
    for (rank, record) in catalog.records.iter().enumerate() {
        if record.population_rank as usize != rank
            || record.vehicle_id.is_empty()
            || !ids.insert(record.vehicle_id.as_str())
        {
            return Err(CheckFault::RouteCatalogInvalid
                .because(format!("invalid population rank or vehicle id at {rank}")));
        }
        let arrival = &record.arrival;
        let error_as = |fault: CheckFault, reason: &str| {
            fault.at(
                [&record.vehicle_id, &record.route_id],
                format!(
                    "population {rank} vehicle {:?}, route {:?}: {reason}",
                    record.vehicle_id, record.route_id
                ),
            )
        };
        let error = |reason: &str| error_as(CheckFault::RouteCatalogInvalid, reason);
        let terminal_error = |reason: &str| error_as(CheckFault::RouteTerminalInvalid, reason);
        if record.source_file_ordinal >= 3
            || !ordinals.insert((record.source_file_ordinal, record.source_vehicle_ordinal))
        {
            return Err(error("invalid or duplicate source vehicle ordinal"));
        }
        let road = record
            .road_edge_ids
            .last()
            .filter(|r| !r.is_empty())
            .ok_or_else(|| error("missing terminal road occurrence"))?;
        if arrival.reference_lane_id.is_empty()
            || arrival.lane_id.is_empty()
            || station_mm(arrival_key(&record.vehicle_id), arrival.reference_length_mm)
                != Some(arrival.position_mm)
        {
            return Err(error("invalid arrival source or derived position"));
        }
        let resolve_source = |raw: &str| {
            let Some(edge) = edge_ordinal(revision, &format!("sumo:{raw}")) else {
                return Err(error("unknown source lane"));
            };
            if revision.traffic().route_steps(edge, None, None).is_err() {
                return Err(error("arrival source must be an external lane"));
            }
            Ok(edge)
        };
        resolve_source(&arrival.reference_lane_id)?;
        let tail = resolve_source(&arrival.lane_id)?;
        let reference = (
            arrival.reference_lane_id.as_str(),
            arrival.reference_length_mm,
        );
        if references
            .insert(road.as_str(), reference)
            .is_some_and(|stored| stored != reference)
        {
            return Err(error("inconsistent reference lane or length for this road"));
        }
        let terminal_id = format!("sumo:{}", cut_key(&arrival.lane_id, arrival.position_mm));
        if terminals.get(record.route_id.as_str()).copied().flatten() != Some(&terminal_id) {
            return Err(terminal_error(&format!(
                "expected terminal cut {terminal_id:?}"
            )));
        }
        let terminal = edge_ordinal(revision, &terminal_id)
            .ok_or_else(|| terminal_error("unknown terminal cut"))?;
        if terminal == tail || !belongs_to_source_lane(revision, &arrival.lane_id, terminal, tail) {
            return Err(terminal_error(
                "terminal cut does not belong to its source lane",
            ));
        }
        if !record.vehicle_profile_id.starts_with("sumo:") {
            return Err(CheckFault::RouteCatalogInvalid.at(
                [&record.vehicle_profile_id],
                format!("invalid SUMO profile id {:?}", record.vehicle_profile_id),
            ));
        }
        let vehicle = route_vehicle(&profiles, &record.vehicle_profile_id).ok_or_else(|| {
            CheckFault::RouteCatalogInvalid.at(
                [&record.vehicle_profile_id],
                format!("unknown vehicle profile {:?}", record.vehicle_profile_id),
            )
        })?;
        users
            .entry(&record.route_id)
            .or_default()
            .insert(&record.vehicle_profile_id, vehicle.registration());
    }
    let mut result = BTreeMap::new();
    for row in catalog.routes {
        let vehicles = users.remove(row.id.as_str()).ok_or_else(|| {
            CheckFault::RouteCatalogInvalid.at(
                [&row.id],
                format!("duplicate or unreferenced route {:?}", row.id),
            )
        })?;
        let input = registration_input(revision, &row, vehicles.into_values())?;
        result.insert(row.id, input);
    }
    if let Some((id, _)) = users.first_key_value() {
        return Err(CheckFault::RouteCatalogInvalid
            .at([id], format!("population references unknown route {id:?}")));
    }
    Ok(result)
}

/// 从稳定车道和窗口标识重建同修订输入；目录和逐车验收共用完整出现检查。
pub(crate) fn registration_input(
    revision: &SharedNetworkRevision,
    row: &Route,
    vehicles: impl IntoIterator<Item = (ParticipantClassOrdinal, Option<VehicleDimensions>)>,
) -> Result<RouteRegisterInput> {
    let edges = row
        .edge_ids
        .iter()
        .map(|id| {
            if !id.starts_with("sumo:") {
                return Err(CheckFault::RouteCatalogInvalid
                    .at([id], format!("invalid SUMO lane id {id:?}")));
            }
            edge_ordinal(revision, id).ok_or_else(|| {
                CheckFault::RouteCatalogInvalid.at([id], format!("unknown lane {id:?}"))
            })
        })
        .collect::<Result<Vec<_>>>()?;
    if edges.is_empty()
        || row
            .handoffs
            .windows(2)
            .any(|w| w[0].source_index >= w[1].source_index)
    {
        return Err(CheckFault::RouteCatalogInvalid.at(
            [&row.id],
            format!("empty route or unordered windows in {:?}", row.id),
        ));
    }
    let mut vehicles = vehicles.into_iter();
    let (first, body) = vehicles.next().ok_or_else(|| {
        CheckFault::RouteCatalogInvalid.at(
            [&row.id],
            format!("no vehicle class for route {:?}", row.id),
        )
    })?;
    let occurrences = read_occurrences(revision, row, &edges, first, body)?;
    for (class, body) in vehicles {
        read_occurrences(revision, row, &edges, class, body)?;
    }
    Ok(RouteRegisterInput::new(edges).with_handoffs(occurrences))
}

/// 编制车道在路口外段与共享直段之间换走廊。仅接受本来源的两个具名切边及其唯一普通后继。
fn belongs_to_source_lane(
    revision: &SharedNetworkRevision,
    raw: &str,
    mut current: LaneEdgeOrdinal,
    tail: LaneEdgeOrdinal,
) -> bool {
    use laneflow_static_network::RouteStep;
    let source = format!("sumo:{raw}");
    let seams =
        [0, 1].map(|part| edge_ordinal(revision, &crate::output::emit::layout_key(&source, part)));
    let relations = revision.traffic().relations();
    let mut first = 0;
    loop {
        let Some(&last) = relations
            .lane_edge_authoring_lane(current)
            .and_then(|l| relations.authoring_edge_chain(l))
            .and_then(|chain| chain.last())
        else {
            return false;
        };
        if last == tail {
            return true;
        }
        let Some(index) = (first..2).find(|&i| seams[i] == Some(last)) else {
            return false;
        };
        let Ok(mut steps) = revision.traffic().route_steps(last, None, None) else {
            return false;
        };
        let Some(RouteStep::Ordinary(next)) = steps.next() else {
            return false;
        };
        if steps.next().is_some() {
            return false;
        }
        first = index + 1;
        current = next;
    }
}

fn read_occurrences(
    revision: &SharedNetworkRevision,
    row: &Route,
    edges: &[LaneEdgeOrdinal],
    class: ParticipantClassOrdinal,
    body: Option<VehicleDimensions>,
) -> Result<Vec<RouteHandoffOccurrence>> {
    let error = |index: usize| {
        CheckFault::RouteCatalogInvalid.at(
            [&row.id],
            format!(
                "route {:?} has invalid occurrence {index} for this vehicle",
                row.id
            ),
        )
    };
    let mut windows = row.handoffs.iter().peekable();
    let mut result = Vec::with_capacity(row.handoffs.len());
    let mut index = 0;
    let mut earliest = 0;
    loop {
        let from = edges[index];
        let mut steps = revision
            .traffic()
            .route_steps(from, Some(class), body)
            .map_err(|_| error(index))?;
        if index + 1 == edges.len() {
            if !can_end_on_external_lane(revision, from) {
                return Err(CheckFault::RouteCatalogInvalid.at(
                    [&row.id],
                    format!(
                        "route {:?} ends on a stop line at occurrence {index}, lane {:?}",
                        row.id, row.edge_ids[index]
                    ),
                ));
            }
            break;
        }
        if windows
            .peek()
            .is_some_and(|w| w.source_index as usize == index)
        {
            let stored = windows.next().expect("window at this occurrence");
            let (occurrence, increasing) =
                resolve_window(revision, class, [from, edges[index + 1]], stored)
                    .ok_or_else(|| error(index))?;
            earliest = reachable_station(earliest, stored.stations_mm, increasing)
                .ok_or_else(|| error(index))?;
            result.push(occurrence);
            index += 1;
        } else {
            let mut matching = steps.by_ref().filter_map(|step| match step {
                RouteStep::Ordinary(to) if edges[index + 1] == to => Some(1),
                RouteStep::Maneuver { append_edges, .. }
                    if edges[index + 1..].starts_with(append_edges) =>
                {
                    Some(append_edges.len())
                }
                _ => None,
            });
            let count = matching
                .next()
                .filter(|&n| n > 0)
                .ok_or_else(|| error(index))?;
            if matching.next().is_some() {
                return Err(error(index));
            }
            index += count;
            earliest = 0;
        }
    }
    if windows.next().is_some() {
        return Err(error(index));
    }
    Ok(result)
}

fn resolve_window(
    revision: &SharedNetworkRevision,
    class: ParticipantClassOrdinal,
    edges: [LaneEdgeOrdinal; 2],
    stored: &RouteWindow,
) -> Option<(RouteHandoffOccurrence, bool)> {
    let [lo, hi] = stored.stations_mm;
    if lo > hi {
        return None;
    }
    let target = revision
        .handoff_targets(edges[0], Some(class))
        .ok()?
        .find(|t| t.edges() == edges)?;
    if !target
        .allowed_stations_mm()
        .any(|[start, end]| start <= lo && hi <= end)
    {
        return None;
    }
    let window = target.window(stored.stations_mm);
    let binding = revision
        .bind_handoff_window(revision.network_revision(), window)
        .ok()?;
    let stable = StableRouteHandoffWindow::from_binding(revision, stored.source_index, binding)?;
    (RouteWindow::from(stable) == *stored).then_some((
        RouteHandoffOccurrence {
            revision: revision.network_revision(),
            source_index: stored.source_index,
            owner: window.owner,
            left_index: window.left_index,
            stations_mm: stored.stations_mm,
        },
        binding.increasing(),
    ))
}
