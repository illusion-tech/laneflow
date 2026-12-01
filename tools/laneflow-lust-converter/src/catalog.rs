//! 从工作负载清单配对的路线目录准备同修订登记输入。
use crate::{
    Result,
    convert::routes::compiled::{
        can_end_on_external_lane, edge_ordinal, invalid, profile_class, reachable_station,
    },
    output::{
        digest::{hex_encode, sha256_digest},
        model::{ManifestFileDigest, Route, RouteWindow},
    },
};
use laneflow_runtime::{RouteHandoffOccurrence, RouteRegisterInput, StableRouteHandoffWindow};
use laneflow_static_contract::{LaneEdgeOrdinal, ParticipantClassOrdinal};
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
    selection: Selection,
    routes: Vec<Route>,
    records: Vec<Record>,
}
#[derive(Deserialize)]
struct Selection {
    selected_count: usize,
    route_catalog_count: usize,
}
#[derive(Deserialize)]
struct Record {
    population_rank: usize,
    vehicle_id: String,
    route_id: String,
    vehicle_profile_id: String,
}

/// 以工作负载清单核对 LFCA 与路线目录，返回可传给 `TrafficWorld::register_route` 的输入。
/// 同一路线的每种入选车辆类别均须能够通过完整机动和登记的横向窗口，终点边须无停止线。
///
/// # Errors
///
/// 清单、目录、版本、摘要或长度不符，引用、类别、路线出现、机动或物理窗口无效时拒绝整份目录。
pub fn read_route_catalog(
    revision: &SharedNetworkRevision,
    manifest: &[u8],
    routes: &[u8],
) -> Result<BTreeMap<String, RouteRegisterInput>> {
    let manifest: Manifest = toml::from_slice(manifest)?;
    if manifest.manifest_version != 1 {
        return Err(invalid(format!(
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
        ("routes.toml", routes.len() as u64, sha256_digest(routes)),
    ] {
        if !manifest
            .files
            .get(name)
            .is_some_and(|row| row.bytes == length && row.sha256 == digest)
        {
            return Err(invalid(format!("manifest does not match {name}")));
        }
    }
    let catalog: Catalog = toml::from_slice(routes)?;
    if catalog.format_version != "0.2" {
        return Err(invalid(format!(
            "unsupported routes.toml version {:?}",
            catalog.format_version
        )));
    }
    let population = catalog.records.len();
    let routes = catalog.routes.len();
    if population != manifest.counts.population_records
        || population != catalog.selection.selected_count
        || routes != manifest.counts.routes
        || routes != catalog.selection.route_catalog_count
    {
        return Err(invalid(
            "manifest, selection and catalog counts do not match".into(),
        ));
    }
    let mut users = BTreeMap::<String, BTreeSet<ParticipantClassOrdinal>>::new();
    let mut ids = BTreeSet::new();
    for (rank, record) in catalog.records.into_iter().enumerate() {
        if record.population_rank != rank
            || record.vehicle_id.is_empty()
            || !ids.insert(record.vehicle_id)
        {
            return Err(invalid(format!(
                "invalid population rank or vehicle id at {rank}"
            )));
        }
        if !record.vehicle_profile_id.starts_with("sumo:") {
            return Err(invalid(format!(
                "invalid SUMO profile id {:?}",
                record.vehicle_profile_id
            )));
        }
        let class = profile_class(revision, &record.vehicle_profile_id).ok_or_else(|| {
            invalid(format!(
                "unknown vehicle profile {:?}",
                record.vehicle_profile_id
            ))
        })?;
        users.entry(record.route_id).or_default().insert(class);
    }
    let mut result = BTreeMap::new();
    for row in catalog.routes {
        let classes = users
            .remove(&row.id)
            .ok_or_else(|| invalid(format!("duplicate or unreferenced route {:?}", row.id)))?;
        let edges = row
            .edge_ids
            .iter()
            .map(|id| {
                if !id.starts_with("sumo:") {
                    return Err(invalid(format!("invalid SUMO lane id {id:?}")));
                }
                edge_ordinal(revision, id).ok_or_else(|| invalid(format!("unknown lane {id:?}")))
            })
            .collect::<Result<Vec<_>>>()?;
        if edges.is_empty()
            || row
                .handoffs
                .windows(2)
                .any(|w| w[0].source_index >= w[1].source_index)
        {
            return Err(invalid(format!(
                "empty route or unordered windows in {:?}",
                row.id
            )));
        }
        let mut occurrences = Vec::new();
        for class in classes {
            occurrences = read_occurrences(revision, &row, &edges, class)?;
        }
        result.insert(
            row.id,
            RouteRegisterInput::new(edges).with_handoffs(occurrences),
        );
    }
    if let Some((id, _)) = users.first_key_value() {
        return Err(invalid(format!(
            "population references unknown route {id:?}"
        )));
    }
    Ok(result)
}

fn read_occurrences(
    revision: &SharedNetworkRevision,
    row: &Route,
    edges: &[LaneEdgeOrdinal],
    class: ParticipantClassOrdinal,
) -> Result<Vec<RouteHandoffOccurrence>> {
    let error = |index: usize| {
        invalid(format!(
            "route {:?} has invalid occurrence {index} for this vehicle class",
            row.id
        ))
    };
    let mut windows = row.handoffs.iter().peekable();
    let mut result = Vec::with_capacity(row.handoffs.len());
    let mut index = 0;
    let mut earliest = 0;
    loop {
        let from = edges[index];
        let mut steps = revision
            .traffic()
            .route_steps(from, Some(class))
            .map_err(|_| error(index))?;
        if index + 1 == edges.len() {
            if !can_end_on_external_lane(revision, from) {
                return Err(invalid(format!(
                    "route {:?} ends on a stop line at occurrence {index}, lane {:?}",
                    row.id, row.edge_ids[index]
                )));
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
