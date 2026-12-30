//! 只读最终制品。用完整的有序边序列识别机动，不能从冲突表反推路径集合。
use super::super::native_curve::Scalar;
use super::*;
use crate::{
    CompilationUnitBuilder, Compiler, PortableDiffBase, PortableEmissionProvenance,
    PortablePublicationCandidate,
};
use laneflow_format::{
    FormatLimits, RegistryCheckedFieldValue as V, RegistryCheckedRowView as Row,
    RegistryCheckedTableView as Table,
};
use source::Layout;
use sweep::Protection;

fn field(r: Row<'_>, t: u16) -> Result<V<'_>> {
    r.field_by_tag(t)
        .ok_or(Failure::Stale)?
        .value()
        .map_err(|_| Failure::Stale)
}
fn number(r: Row<'_>, t: u16) -> Result<u32> {
    match field(r, t)? {
        V::U32(x) => Ok(x),
        V::U8(x) => Ok(x.into()),
        _ => Err(Failure::Stale),
    }
}
fn time(r: Row<'_>, tag: u16) -> Result<u64> {
    match field(r, tag)? {
        V::U64(x) => Ok(x),
        _ => Err(Failure::Stale),
    }
}
fn float(r: Row<'_>, t: u16) -> Result<f64> {
    match field(r, t)? {
        V::F32(x) => Ok(x.into()),
        V::F64(x) => Ok(x),
        _ => Err(Failure::Stale),
    }
}
fn ordinals(r: Row<'_>, t: u16) -> Result<Vec<u32>> {
    let V::OrdinalVectorU32(items) = field(r, t)? else {
        return Err(Failure::Stale);
    };
    (0..items.len())
        .map(|n| items.get(n).ok_or(Failure::Stale))
        .collect()
}
fn records(r: Row<'_>, t: u16) -> Result<impl Iterator<Item = Row<'_>>> {
    let V::RecordVector(items) = field(r, t)? else {
        return Err(Failure::Stale);
    };
    Ok(items.rows())
}
fn require(condition: bool) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(Failure::Stale)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Chord {
    pub endpoints: [[f64; 2]; 2],
    pub direction: [f64; 2],
    pub along: [Scalar; 2],
    pub minimum_progress_mm: f64,
    pub native: Option<(u32, [f64; 2], NativeChordBounds)>,
}
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Edge {
    pub id: LaneEdgeId,
    pub length: u32,
    pub speed: u32,
    pub chords: Vec<Chord>,
}
#[derive(Debug, PartialEq)]
pub(super) struct Route {
    pub edges: Vec<Edge>,
    pub entry: usize,
    pub exit: usize,
}
pub(super) struct Observed {
    ends: [[f32; 3]; 2],
    segment: u32,
    interval: [f64; 2],
    bounds: NativeChordBounds,
}

pub(super) fn compile(
    layout: &Layout,
    limits: &CompileProfile,
    source: &[u8],
    budget: &mut Budget,
) -> Result<(PortablePublicationCandidate, Vec<Vec<Observed>>)> {
    let input =
        RoadEditingModuleInput::try_new(DOCUMENT, source, None).map_err(|_| Failure::Stale)?;
    let mut reader = RoadEditingCurveReader::try_new(input, limits)?;
    for (i, c) in layout.connectors.iter().enumerate() {
        budget.charge(i, 1)?;
        require(
            reader
                .read(RoadEditingCurveOwner::ExplicitEdge(&c.key))?
                .as_ref()
                == Some(&c.curve),
        )?;
    }
    let mut builder = CompilationUnitBuilder::new(limits.clone());
    let mut native: Vec<Vec<Observed>> = layout.connectors.iter().map(|_| Vec::new()).collect();
    let mut issue = None;
    builder.add_road_editing_module_with_native_chords(input, |c| {
        if issue.is_some() {
            return;
        }
        let Some(i) = layout.connectors.iter().position(|x| x.key == c.target_key) else {
            issue = Some(Failure::Stale);
            return;
        };
        if let Err(e) = budget.charge(i, 1) {
            issue = Some(e);
            return;
        }
        if c.backward
            || !c.target_owners.is_empty()
            || c.target_kind != laneflow_static_contract::EntityKind::LaneEdge
        {
            issue = Some(Failure::Stale);
            return;
        }
        native[i].push(Observed {
            ends: c.endpoints,
            segment: c.segment_ordinal,
            interval: c.parameters,
            bounds: c.bounds,
        });
    })?;
    if let Some(e) = issue {
        return Err(e);
    }
    let output = Compiler::new().compile(builder.build()?)?;
    let candidate = crate::emit_portable_candidate(
        &output,
        &PortableEmissionProvenance::try_new(TOOL).map_err(Failure::Emit)?,
        FormatLimits::HARD,
        PortableDiffBase::Genesis,
    )
    .map_err(Failure::Emit)?;
    laneflow_format::verify_borrowed_turn_bundle(
        candidate.canonical_artifact().bytes(),
        candidate.source_map().bytes(),
        candidate.semantic_diff().bytes(),
        FormatLimits::HARD,
    )
    .map_err(Failure::Read)?;
    Ok((candidate, native))
}

fn geometry(
    row: Row<'_>,
    length: u32,
    native: Option<&[Observed]>,
    budget: &mut Budget,
) -> Result<Vec<Chord>> {
    let points = records(row, 4)?
        .map(|p| Ok([float(p, 1)?, float(p, 2)?, float(p, 3)?]))
        .collect::<Result<Vec<_>>>()?;
    let total = float(row, 3)?;
    require(total > 0. && points.len() >= 2)?;
    let mut chords = Vec::new();
    let mut previous = 0.;
    let mut index = 0;
    let mut segment = 1;
    let mut parameter = 0.;
    for (n, r) in records(row, 5)?.enumerate() {
        budget.charge(0, 1)?;
        let end = float(r, 2)?;
        let a = points[n];
        let b = *points.get(n + 1).ok_or(Failure::Stale)?;
        require(end > previous && a[1] == 0. && b[1] == 0.)?;
        let mut bounds = None;
        if let Some(observed) = native
            && n != 0
            && n + 2 != points.len()
        {
            let item = observed.get(index).ok_or(Failure::Stale)?;
            require(
                item.ends.map(|p| p.map(f64::from)) == [a, b]
                    && item.segment == segment
                    && item.interval[0] == parameter
                    && item.interval[1] > parameter
                    && item.interval[1] <= 1.,
            )?;
            parameter = item.interval[1];
            if parameter == 1. {
                segment += 1;
                parameter = 0.;
            }
            bounds = Some((item.segment, item.interval, item.bounds));
            index += 1;
        }
        let s = Scalar::exact;
        // 整条边的两端是确切站位。内部接缝保留区间，供转向起止点向外取整。
        let along = [previous, end].map(|v| {
            if v == 0. {
                s(0.)
            } else if v == total {
                s(f64::from(length))
            } else {
                s(v) / s(total) * s(f64::from(length))
            }
        });
        // 用累计弧长之差直接算分母下界，避免两个很接近的换算结果相减丢失精度。
        let minimum_progress_mm = ((s(end) - s(previous)) * s(f64::from(length)) / s(total)).lo;
        require(minimum_progress_mm > 0.)?;
        chords.push(Chord {
            endpoints: [[a[0], a[2]], [b[0], b[2]]],
            direction: [float(r, 3)?, float(r, 5)?],
            along,
            minimum_progress_mm,
            native: bounds,
        });
        previous = end;
    }
    require(previous == total && chords.len() + 1 == points.len())?;
    if let Some(observed) = native {
        require(index == observed.len() && segment == 4 && parameter == 0.)?;
    } else {
        require(chords.len() == 1)?;
    }
    Ok(chords)
}

pub(super) fn read(
    j: &Junction,
    layout: &Layout,
    lfca: &[u8],
    native: &[Vec<Observed>],
    protection: Option<&Protection>,
    budget: &mut Budget,
) -> Result<Vec<Route>> {
    let view = laneflow_format::inspect_borrowed_turns(lfca, FormatLimits::HARD)
        .map_err(|_| Failure::Stale)?;
    view.checked_network_revision()
        .map_err(|_| Failure::Stale)?;
    let table = |section, t| {
        view.registry_view()
            .section(section)
            .and_then(|s| s.table(t))
            .ok_or(Failure::Stale)
    };
    let entity = |t| table(2, t);
    signals(j, entity(10)?, entity(11)?, entity(12)?)?;
    let header = table(0, 0)?.row(0).ok_or(Failure::Stale)?;
    require(
        number(header, 7)? == j.design.minimums.front_mm
            && number(header, 8)? == j.design.minimums.rear_mm,
    )?;
    let mut edges = Vec::new();
    let mut next = Vec::new();
    for r in entity(3)?.rows() {
        let V::StableId128(id) = field(r, 2)? else {
            return Err(Failure::Stale);
        };
        let id = LaneEdgeId::from_untyped(id);
        let n = number(r, 1)?;
        require(n as usize == edges.len())?;
        let length = number(r, 3)?;
        let observed = layout
            .connectors
            .iter()
            .position(|c| c.id == id && c.turn.is_some())
            .map(|i| native[i].as_slice());
        let geo = table(4, 1)?.row(n).ok_or(Failure::Stale)?;
        require(number(geo, 1)? == n && number(geo, 2)? == 0)?;
        edges.push(Edge {
            id,
            length,
            speed: number(r, 4)?,
            chords: geometry(geo, length, observed, budget)?,
        });
        next.push(ordinals(r, 5)?);
    }
    let index = |id| {
        edges
            .iter()
            .position(|e| e.id == id)
            .map(|n| n as u32)
            .ok_or(Failure::Stale)
    };
    let mut chains = Vec::new();
    for (road, parts) in layout.roads.iter().enumerate() {
        let chain = parts
            .iter()
            .map(|p| index(p.id))
            .collect::<Result<Vec<_>>>()?;
        for (n, &edge) in chain.iter().enumerate() {
            require(next[edge as usize].as_slice() == chain.get(n + 1).copied().as_slice())?;
            let actual = &edges[edge as usize];
            let [a, b] = parts[n].stations;
            let r = &j.roads[road];
            let axis = usize::from(r.heading.vector()[0] == 0.);
            require(actual.speed == r.speed_mm_s && u64::from(actual.length) == a.abs_diff(b))?;
            for (point, station) in actual.chords[0].endpoints.into_iter().zip([a, b]) {
                let mut expected = r.at(0.);
                expected[axis] = station as f64 / 1_000.;
                require(point == expected.map(|v| f64::from(v as f32)))?;
            }
        }
        chains.push(chain);
    }
    let paths = entity(6)?;
    require(
        paths.row_count() as usize == j.paths.len()
            && entity(7)?.row_count() == paths.row_count()
            && entity(8)?.row_count() == 0,
    )?;
    let mut routes = Vec::new();
    let mut owners = vec![None; j.paths.len()];
    let mut inside = std::collections::BTreeSet::new();
    for (i, m) in j.paths.iter().enumerate() {
        let a = &chains[m.entry];
        let b = &chains[m.exit];
        let mut sequence = a.clone();
        let entry = sequence.len() - 1;
        let internal = |road: usize, chain: &mut Vec<u32>| -> Result<()> {
            let r = &j.roads[road];
            if r.internal_mm > 0 {
                let n = index(curve::edge_id(&format!("inside-{road}"))?)?;
                let actual = &edges[n as usize];
                require(actual.length == r.internal_mm && actual.speed == r.speed_mm_s)?;
                chain.push(n);
            }
            Ok(())
        };
        internal(m.entry, &mut sequence)?;
        let connector = index(layout.connectors[i].id)?;
        require(edges[connector as usize].speed == m.speed_mm_s)?;
        sequence.push(connector);
        internal(m.exit, &mut sequence)?;
        let exit = sequence.len();
        for &edge in &sequence[entry + 1..exit] {
            require(next[edge as usize].is_empty())?;
            inside.insert(edge);
        }
        sequence.extend_from_slice(b);
        let mut matched = false;
        for p in paths.rows() {
            budget.charge(i, 1)?;
            if ordinals(p, 4)? != sequence[entry..=exit] {
                continue;
            }
            let n = number(p, 1)?;
            let slot = owners.get_mut(n as usize).ok_or(Failure::Stale)?;
            require(!matched && slot.replace(i).is_none() && ordinals(p, 6)?.is_empty())?;
            matched = true;
            let gates = ordinals(p, 5)?;
            let &[g] = gates.as_slice() else {
                return Err(Failure::Stale);
            };
            let gate = entity(7)?.row(g).ok_or(Failure::Stale)?;
            let stop = entity(9)?.row(number(gate, 5)?).ok_or(Failure::Stale)?;
            require(
                number(gate, 3)? == n
                    && number(gate, 4)? == 0
                    && number(stop, 3)? == sequence[entry]
                    && ordinals(stop, 4)?.contains(&g)
                    && number(gate, 6)? == u32::from(j.signal.is_some()),
            )?;
            let v = m.vehicle;
            require(
                [number(p, 7)?, number(p, 8)?, number(p, 9)?, number(p, 10)?]
                    == [v.width_mm, v.front_mm, v.rear_mm, v.length_mm],
            )?;
            if let Some(t) = layout.connectors[i].turn {
                require(
                    number(p, 11)? == 1
                        && float(p, 12)? == t.minimum_rear_radius_m
                        && float(p, 13)? == t.maximum_curvature_rate_per_m2
                        && number(p, 14)? == t.verified_speed_mm_s
                        && number(p, 15)? == 0,
                )?;
            } else {
                require(number(p, 11)? == 0)?;
            }
        }
        require(matched)?;
        let edges = sequence
            .iter()
            .map(|n| edges[*n as usize].clone())
            .collect::<Vec<_>>();
        for pair in edges.windows(2) {
            require(
                pair[0].chords.last().ok_or(Failure::Stale)?.endpoints[1]
                    == pair[1].chords[0].endpoints[0],
            )?;
        }
        routes.push(Route { edges, entry, exit });
    }
    let internal = table(3, 0)?;
    require(
        internal.row_count() as usize == inside.len()
            && inside.len() + chains.iter().map(Vec::len).sum::<usize>() == edges.len(),
    )?;
    for row in internal.rows() {
        require(number(row, 2)? == 0 && inside.remove(&number(row, 1)?))?;
    }
    if let Some(p) = protection {
        let mut streams = vec![None; p.paths.len()];
        let mut actual = vec![Vec::new(); p.zones.len()];
        for stream in entity(21)?.rows() {
            let ordinal = number(stream, 4)?;
            let i = owners
                .get(ordinal as usize)
                .copied()
                .flatten()
                .ok_or(Failure::Stale)?;
            require(streams[i].replace(number(stream, 1)?).is_none() && number(stream, 3)? == 0)?;
            let gate = ordinals(paths.row(ordinal).ok_or(Failure::Stale)?, 5)?[0];
            for passage in records(stream, 5)? {
                budget.charge(i, 1)?;
                let zone = number(passage, 1)? as usize;
                let v = j.paths[i].vehicle;
                require(
                    number(passage, 2)? == 0
                        && number(passage, 3)? == gate
                        && [
                            number(passage, 8)?,
                            number(passage, 9)?,
                            number(passage, 10)?,
                            number(passage, 11)?,
                            number(passage, 12)?,
                            number(passage, 13)?,
                        ] == [
                            v.width_mm,
                            j.design.minimums.front_mm,
                            v.front_mm,
                            j.design.minimums.rear_mm,
                            v.rear_mm,
                            2,
                        ],
                )?;
                let at = number(passage, 6)? as usize;
                let add = match number(passage, 5)? {
                    1 => 0,
                    2 => number(passage, 7)?,
                    _ => return Err(Failure::Stale),
                };
                let distance = p.paths[i].distance(at, add)?;
                actual
                    .get_mut(zone)
                    .ok_or(Failure::Stale)?
                    .push((i, distance));
            }
        }
        for row in &mut actual {
            row.sort_unstable();
        }
        actual.sort_unstable();
        let mut expected = p
            .zones
            .iter()
            .map(|z| vec![(z.pair[0], z.end[0]), (z.pair[1], z.end[1])])
            .collect::<Vec<_>>();
        expected.sort_unstable();
        require(actual == expected)?;
        policies(j, p, &streams, table(3, 2)?, table(3, 3)?, table(3, 4)?)?;
    }
    Ok(routes)
}

fn signals(
    j: &Junction,
    groups: Table<'_>,
    controllers: Table<'_>,
    phases: Table<'_>,
) -> Result<()> {
    let count = u32::from(j.signal.is_some());
    require(
        groups.row_count() == count
            && controllers.row_count() == count
            && phases.row_count() == 3 * count,
    )?;
    if let Some(plan) = &j.signal {
        let controller = controllers.row(0).ok_or(Failure::Stale)?;
        require(
            time(controller, 3)? == 0
                && time(controller, 4)? == plan.phases_ms.into_iter().map(u64::from).sum::<u64>()
                && ordinals(controller, 5)? == [0],
        )?;
        let order = ordinals(controller, 6)?;
        require(order.len() == 3)?;
        for (n, phase) in order.into_iter().enumerate() {
            let row = phases.row(phase).ok_or(Failure::Stale)?;
            let mut states = records(row, 5)?;
            let state = states.next().ok_or(Failure::Stale)?;
            require(
                number(row, 3)? == 0
                    && time(row, 4)? == u64::from(plan.phases_ms[n])
                    && states.next().is_none()
                    && number(state, 1)? == 0
                    && number(state, 2)? == [2, 1, 0][n],
            )?;
        }
    }
    Ok(())
}

fn policies(
    j: &Junction,
    p: &Protection,
    streams: &[Option<u32>],
    gaps: Table<'_>,
    rules: Table<'_>,
    gates: Table<'_>,
) -> Result<()> {
    use crate::{GateInterpretation, GateProhibition};
    let (kind, ban) = if j.signal.is_some() {
        (GateInterpretation::PermissiveGroup, GateProhibition::OnRed)
    } else {
        (GateInterpretation::Uncontrolled, GateProhibition::None)
    };
    let mut ids = std::collections::BTreeSet::new();
    for r in gates.rows() {
        let id = number(r, 3)?;
        require(
            (id as usize) < j.paths.len()
                && ids.insert(id)
                && r.field_by_tag(4).is_none()
                && number(r, 5)? == u32::from(kind.code())
                && number(r, 6)? == u32::from(ban.code()),
        )?;
    }
    require(ids.len() == j.paths.len())?;
    ids.clear();
    let mut needs_gap = false;
    for r in rules.rows() {
        let id = number(r, 3)?;
        let i = streams
            .iter()
            .position(|s| *s == Some(id))
            .ok_or(Failure::Stale)?;
        let borrowed = p.paths[i].steering.is_some();
        require(
            ids.insert(id)
                && r.field_by_tag(4).is_none()
                && matches!(field(r,5)?,V::I32(x) if x==i32::from(!borrowed)),
        )?;
        let mut targets = Vec::new();
        if borrowed {
            for zone in &p.zones {
                if let Some(side) = zone.pair.iter().position(|&path| path == i) {
                    let other = zone.pair[1 - side];
                    if p.paths[other].steering.is_none() {
                        targets.push(streams[other].ok_or(Failure::Stale)?);
                    }
                }
            }
        }
        let mut actual = ordinals(r, 6)?;
        actual.sort_unstable();
        targets.sort_unstable();
        require(actual == targets)?;
        if targets.is_empty() {
            require(r.field_by_tag(7).is_none())?;
        } else {
            needs_gap = true;
            require(matches!(field(r, 7)?, V::Utf8("borrow")))?;
        }
    }
    require(
        ids.len() == streams.iter().flatten().count() && gaps.row_count() == u32::from(needs_gap),
    )?;
    if needs_gap {
        let gap = gaps.row(0).ok_or(Failure::Stale)?;
        require(
            matches!(field(gap, 2)?, V::Utf8("borrow"))
                && [time(gap, 4)?, time(gap, 5)?, time(gap, 6)?] == j.gaps_ms.map(u64::from),
        )?;
    }
    Ok(())
}
