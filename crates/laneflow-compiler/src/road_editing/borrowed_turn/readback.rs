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
    source: &Sources,
    budget: &mut Budget,
) -> Result<(PortablePublicationCandidate, Vec<Vec<Observed>>)> {
    let input = RoadEditingModuleInput::try_new(DOCUMENT, source.main.as_bytes(), None)
        .map_err(|_| Failure::Stale)?;
    let mut reader = RoadEditingCurveReader::try_new(input, limits)?;
    if let Some(crest) = layout.crest {
        budget.charge(crest.left, 6)?;
        let extra = source.extra()?.ok_or(Failure::Stale)?;
        let mut corridor = RoadEditingCurveReader::try_new(extra, limits)?;
        let key = &layout.roads[crest.left][0].key;
        require(corridor.read(RoadEditingCurveOwner::Alignment(key))? == Some(crest.program()?))?;
    }
    for (i, parts) in layout.roads.iter().enumerate() {
        for part in parts {
            if let Some(ramp) = part.ramp {
                budget.charge(i, 1)?;
                require(
                    reader.read(RoadEditingCurveOwner::Alignment(&part.key))?
                        == Some(ramp.program()?),
                )?;
            }
        }
    }
    for (i, c) in layout.connectors.iter().enumerate() {
        budget.charge(i, 1)?;
        let Some(curve) = &c.curve else { continue };
        require(
            reader
                .read(RoadEditingCurveOwner::ExplicitEdge(&c.key))?
                .as_ref()
                == Some(curve),
        )?;
    }
    let mut builder = CompilationUnitBuilder::new(limits.clone());
    if let Some(extra) = source.extra()? {
        builder.add_road_editing_module(extra)?;
    }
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
        laneflow_format::ExpectedSemanticDiffBase::Genesis,
        FormatLimits::HARD,
    )
    .map_err(Failure::Read)?;
    Ok((candidate, native))
}

impl Trial {
    /// 读取实际重放的连接走廊文档，供隔离验证从原控制点独立重建高程。
    ///
    /// # Errors
    /// 走廊缺失或不能按本次编译档重新准入时拒绝。
    pub fn corridor_curves(&self) -> Result<RoadEditingCurveReader<'_>> {
        let input = self.source.extra()?.ok_or(Failure::Stale)?;
        Ok(RoadEditingCurveReader::try_new(input, &self.limits)?)
    }

    /// 只读本次隔离编制所保存的主文档曲线。不能替换输入或取得编译档。
    ///
    /// # Errors
    /// 来源不能按本次编译档重新准入时拒绝。
    pub fn source_curves(&self) -> Result<RoadEditingCurveReader<'_>> {
        let input = RoadEditingModuleInput::try_new(DOCUMENT, self.source.main.as_bytes(), None)
            .map_err(|_| Failure::Stale)?;
        Ok(RoadEditingCurveReader::try_new(input, &self.limits)?)
    }

    /// 从目标来源重编，生成以前一份已重放制品为基线的 LFSD。只供隔离切换验收。
    ///
    /// # Errors
    /// 实际基线、目标 LFCA、LFSM 或绑定与编制结果不一致时拒绝。
    pub fn diff_from(&self, previous: &Trial) -> Result<Vec<u8>> {
        let TrialObjects {
            main: source,
            artifacts: [network, map, _],
            ..
        } = self.objects();
        let input =
            RoadEditingModuleInput::try_new(DOCUMENT, source, None).map_err(|_| Failure::Stale)?;
        let mut builder = CompilationUnitBuilder::new(self.limits.clone());
        if let Some(extra) = self.source.extra()? {
            builder.add_road_editing_module(extra)?;
        }
        builder.add_road_editing_module(input)?;
        let output = Compiler::new().compile(builder.build()?)?;
        let base = laneflow_format::inspect_borrowed_turns(
            previous.objects().artifacts[0],
            FormatLimits::HARD,
        )
        .map_err(|_| Failure::Stale)?;
        let candidate = crate::emit_portable_candidate(
            &output,
            &PortableEmissionProvenance::try_new(TOOL).map_err(Failure::Emit)?,
            FormatLimits::HARD,
            PortableDiffBase::Artifact(base),
        )
        .map_err(Failure::Emit)?;
        require(
            candidate.canonical_artifact().bytes() == network
                && candidate.source_map().bytes() == map,
        )?;
        let diff = candidate.semantic_diff().bytes();
        laneflow_format::verify_borrowed_turn_bundle(
            network,
            map,
            diff,
            candidate.expected_semantic_diff_base(),
            FormatLimits::HARD,
        )
        .map_err(Failure::Read)?;
        Ok(diff.to_vec())
    }
}

fn geometry(
    row: Row<'_>,
    length: u32,
    native: Option<&[Observed]>,
    ramp: Option<plateau::Ramp>,
    crest: Option<(crest::Crest, usize)>,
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
        require(end > previous)?;
        if let Some(approach) = ramp {
            require(native.is_none() && approach.matches(a, b))?;
        } else if let Some((profile, side)) = crest {
            let progress = [previous, end].map(|s| s / total * f64::from(length));
            require(
                length == profile.length_mm
                    && native.is_none()
                    && profile.matches(side, a, b, progress),
            )?;
        } else {
            require(a[1] == 0. && b[1] == 0.)?;
        }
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
    } else if ramp.is_none() && crest.is_none() {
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
    let groups = signals(j, entity(10)?, entity(11)?, entity(12)?)?;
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
            .position(|c| c.id == id && c.bend.is_some())
            .map(|i| native[i].as_slice());
        let ramp = if j.plateau.is_some() {
            // 每条外接带只有一段。把逐边比对稳定身份的最坏成本计入两遍编制。
            budget.charge(0, layout.roads.len() as u64)?;
            layout
                .roads
                .iter()
                .flatten()
                .find(|p| p.id == id)
                .and_then(|p| p.ramp)
        } else {
            None
        };
        let crest = layout
            .crest
            .and_then(|c| c.edges.iter().position(|&e| e == id).map(|side| (c, side)));
        let geo = table(4, 1)?.row(n).ok_or(Failure::Stale)?;
        require(number(geo, 1)? == n && number(geo, 2)? == 0)?;
        edges.push(Edge {
            id,
            length,
            speed: number(r, 4)?,
            chords: geometry(geo, length, observed, ramp, crest, budget)?,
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
    // 不能仅由两条边的中心线推断相邻许可。核对实际所属区段、成员顺序和两个站位。
    let extents = table(8, 6)?;
    let rules = table(8, 9)?;
    let mut requested = std::collections::BTreeMap::new();
    for access in [j.crossing, j.corridor_crossing].into_iter().flatten() {
        let road = j
            .accesses
            .get(access)
            .and_then(|a| a.sides.first())
            .ok_or(Failure::Stale)?
            .0;
        require(
            requested
                .insert(index(layout.roads[road][0].id)?, access)
                .is_none(),
        )?;
    }
    require(
        extents.row_count() as usize == requested.len() && rules.row_count() == extents.row_count(),
    )?;
    for (n, extent) in extents.rows().enumerate() {
        let section = number(extent, 2)?;
        let members = ordinals(entity(1)?.row(section).ok_or(Failure::Stale)?, 5)?;
        require(members.len() == 2)?;
        let first = ordinals(entity(2)?.row(members[0]).ok_or(Failure::Stale)?, 4)?;
        let [edge] = first[..] else {
            return Err(Failure::Stale);
        };
        let access = requested.remove(&edge).ok_or(Failure::Stale)?;
        let [(left, low, high), (right, ..)] =
            j.accesses.get(access).ok_or(Failure::Stale)?.sides[..]
        else {
            return Err(Failure::Stale);
        };
        let rule = rules.row(n as u32).ok_or(Failure::Stale)?;
        require(
            matches!(field(extent, 1)?, V::U16(2))
                && number(extent, 3)? == 0
                && number(extent, 4)? == 1
                && matches!(field(extent, 5)?, V::Utf8("cross"))
                && number(rule, 1)? == n as u32
                && number(rule, 2)? == 3
                && number(rule, 3)? == 1,
        )?;
        for (lane, road) in members.into_iter().zip([left, right]) {
            let r = entity(2)?.row(lane).ok_or(Failure::Stale)?;
            require(
                number(r, 3)? == section && ordinals(r, 4)? == [index(layout.roads[road][0].id)?],
            )?;
        }
        let anchors = table(8, 1)?;
        let inward = layout.entry[left];
        let bounds = if inward { [high, low] } else { [low, high] };
        for (tag, offset) in [6, 7].into_iter().zip(bounds) {
            let row = anchors.row(number(extent, tag)?).ok_or(Failure::Stale)?;
            let station = time(row, 1)?;
            let expected = if inward {
                i64::from(j.roads[left].outside_mm) - i64::from(offset)
            } else {
                i64::from(offset)
            };
            require(i64::try_from(station) == Ok(expected))?;
        }
    }
    let facilities = entity(13)?;
    require(
        facilities.row_count() == u32::from(j.parking.is_some()) && entity(14)?.row_count() == 0,
    )?;
    if let Some(pool) = &j.parking {
        let row = facilities.row(0).ok_or(Failure::Stale)?;
        require(number(row, 4)? == pool.capacity && ordinals(row, 3)?.is_empty())?;
        for (tag, points) in [(5, &pool.entries), (6, &pool.exits)] {
            let mut actual = records(row, tag)?
                .map(|r| Ok((number(r, 1)?, number(r, 2)?)))
                .collect::<Result<Vec<_>>>()?;
            let mut expected = points
                .iter()
                .map(|&p| {
                    let (part, mm) = layout.parking_point(j, p)?;
                    Ok((index(part.id)?, mm))
                })
                .collect::<Result<Vec<_>>>()?;
            actual.sort_unstable();
            expected.sort_unstable();
            require(actual == expected)?;
        }
    }
    let mut chains = Vec::new();
    for (road, parts) in layout.roads.iter().enumerate() {
        let chain = parts
            .iter()
            .map(|p| index(p.id))
            .collect::<Result<Vec<_>>>()?;
        for (n, &edge) in chain.iter().enumerate() {
            let mut expected = Vec::new();
            if let Some(&successor) = chain.get(n + 1) {
                expected.push(successor);
            } else {
                let inlet = layout.links.destination(road);
                for m in j.paths.iter().filter(|m| m.entry == inlet) {
                    let a = &j.roads[inlet];
                    let b = &j.roads[m.exit];
                    if m.shape == Shape::Straight
                        && a.internal_mm == 0
                        && b.internal_mm == 0
                        && a.boundary_mm == b.boundary_mm
                    {
                        expected.push(index(layout.roads[m.exit][0].id)?);
                    }
                }
                expected.sort_unstable();
            }
            require(next[edge as usize] == expected)?;
            let actual = &edges[edge as usize];
            let [a, b] = parts[n].stations;
            let r = &j.roads[road];
            let axis = usize::from(r.heading.vector()[0] == 0.);
            require(actual.speed == r.speed_mm_s && u64::from(actual.length) == a.abs_diff(b))?;
            let ends = [
                actual.chords[0].endpoints[0],
                actual.chords.last().ok_or(Failure::Stale)?.endpoints[1],
            ];
            for (point, station) in ends.into_iter().zip([a, b]) {
                let mut expected = r.at(0.);
                expected[axis] = station as f64 / 1_000.;
                require(point == expected.map(|v| f64::from(v as f32)))?;
            }
        }
        chains.push(chain);
    }
    for c in &j.connections {
        require(chains[c.entry] == chains[c.exit])?;
    }
    // 路口的规范序号由稳定身份决定，和作者输入次序无关。
    let junctions = entity(4)?;
    let movements = entity(5)?;
    let mut junction_ids = std::collections::BTreeMap::new();
    for road in &j.roads {
        if junction_ids.contains_key(&road.junction) {
            continue;
        }
        budget.charge(0, junctions.row_count().into())?;
        junction_ids.insert(
            road.junction,
            stable_ordinal(
                junctions,
                laneflow_static_contract::EntityKind::Junction,
                &Junction::key(road.junction),
            )?,
        );
    }
    require(
        junction_ids.len() == junctions.row_count() as usize
            && movements.row_count() as usize == j.paths.len(),
    )?;
    let owner = |i: usize| junction_ids.get(&j.owner(i)).copied().ok_or(Failure::Stale);
    let paths = entity(6)?;
    require(
        paths.row_count() as usize == j.paths.len()
            && entity(7)?.row_count() == paths.row_count()
            && entity(8)?.row_count() == 0,
    )?;
    let mut routes = Vec::new();
    let mut owners = vec![None; j.paths.len()];
    let mut inside = std::collections::BTreeMap::new();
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
        if layout.connectors[i].curve.is_some() {
            let connector = index(layout.connectors[i].id)?;
            require(edges[connector as usize].speed == m.speed_mm_s)?;
            sequence.push(connector);
        } else {
            require(index(layout.connectors[i].id).is_err())?;
        }
        internal(m.exit, &mut sequence)?;
        let exit = sequence.len();
        for &edge in &sequence[entry + 1..exit] {
            require(next[edge as usize].is_empty())?;
            let expected = owner(i)?;
            require(
                inside
                    .insert(edge, expected)
                    .is_none_or(|old| old == expected),
            )?;
        }
        sequence.extend_from_slice(b);
        let mut matched = false;
        for p in paths.rows() {
            budget.charge(i, 1)?;
            if ordinals(p, 4)? != sequence[entry..=exit] {
                continue;
            }
            let n = number(p, 1)?;
            let parent = number(p, 3)?;
            let movement = movements.row(parent).ok_or(Failure::Stale)?;
            let junction = junctions.row(owner(i)?).ok_or(Failure::Stale)?;
            require(
                number(movement, 3)? == owner(i)?
                    && ordinals(movement, 6)? == [n]
                    && ordinals(junction, 3)?.contains(&parent),
            )?;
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
            if let Some(plan) = &j.signal {
                let (id, local) = plan.path_groups[i];
                let group = groups[usize::from(id)][usize::from(local)];
                require(
                    number(gate, 7)? == group
                        && ordinals(entity(10)?.row(group).ok_or(Failure::Stale)?, 4)?.contains(&g),
                )?;
            } else {
                require(gate.field_by_tag(7).is_none())?;
            }
            let v = m.vehicle;
            require(
                [number(p, 7)?, number(p, 8)?, number(p, 9)?, number(p, 10)?]
                    == [v.width_mm, v.front_mm, v.rear_mm, v.length_mm],
            )?;
            if let Some(t) = layout.connectors[i].turn() {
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
            && inside.len()
                + chains
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| layout.links.origin(*i) == *i)
                    .map(|(_, chain)| chain.len())
                    .sum::<usize>()
                == edges.len(),
    )?;
    for row in internal.rows() {
        require(inside.remove(&number(row, 1)?) == Some(number(row, 2)?))?;
    }
    if let Some(p) = protection {
        // 注册表按实际表序排列，编号 0x0014 留空，0x0015 的下标是 19。
        let zones = entity(19)?;
        require(zones.row_count() as usize == p.zones.len())?;
        require(entity(21)?.row_count() as usize == p.flows.len())?;
        let mut actual = vec![Vec::new(); p.zones.len()];
        for stream in entity(21)?.rows() {
            let ordinal = number(stream, 4)?;
            let i = owners
                .get(ordinal as usize)
                .copied()
                .flatten()
                .ok_or(Failure::Stale)?;
            require(number(stream, 3)? == owner(i)?)?;
            let gate = ordinals(paths.row(ordinal).ok_or(Failure::Stale)?, 5)?[0];
            for passage in records(stream, 5)? {
                budget.charge(i, 1)?;
                let zone = number(passage, 1)? as usize;
                require(number(zones.row(zone as u32).ok_or(Failure::Stale)?, 3)? == owner(i)?)?;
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
                    .push((i, distance, number(stream, 1)?));
            }
        }
        // 同门的流按实际通行段区分，不能用门序号或源文件中的行序猜测。
        let mut by_pair = std::collections::BTreeMap::new();
        for mut row in actual {
            row.sort_unstable();
            let [a, b] = row.as_slice() else {
                return Err(Failure::Stale);
            };
            require(
                by_pair
                    .insert([a.0, b.0], [(a.1, a.2), (b.1, b.2)])
                    .is_none(),
            )?;
        }
        let mut streams = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for flow in &p.flows {
            let mut stream = None;
            for &(z, side) in &flow.passages {
                let zone = &p.zones[z];
                let (distance, id) = by_pair.get(&zone.pair).ok_or(Failure::Stale)?[side];
                require(
                    zone.pair[side] == flow.path
                        && distance == zone.end[side]
                        && *stream.get_or_insert(id) == id,
                )?;
            }
            let id = stream.ok_or(Failure::Stale)?;
            require(seen.insert(id))?;
            streams.push(id);
        }
        policies(j, p, &streams, table(3, 2)?, table(3, 3)?, table(3, 4)?)?;
    }
    Ok(routes)
}

fn signals(
    j: &Junction,
    groups: Table<'_>,
    controllers: Table<'_>,
    phases: Table<'_>,
) -> Result<Vec<Vec<u32>>> {
    use laneflow_static_contract::EntityKind;
    let Some(plan) = &j.signal else {
        require(
            [groups, controllers, phases]
                .iter()
                .all(|t| t.row_count() == 0),
        )?;
        return Ok(Vec::new());
    };
    let count: usize = (0..plan.controllers.len()).map(|id| plan.groups(id)).sum();
    require(
        groups.row_count() as usize == count
            && controllers.row_count() as usize == plan.controllers.len()
            && phases.row_count() as usize == 3 * count,
    )?;
    let mut by_controller = Vec::new();
    for (id, timing) in plan.controllers.iter().enumerate() {
        // 组号仅在所属控制器内有意义。按稳定身份查两层规范序号。
        let controller_id = stable_ordinal(
            controllers,
            EntityKind::SignalController,
            &Signal::controller_key(id),
        )?;
        let controller = controllers.row(controller_id).ok_or(Failure::Stale)?;
        let mut group_ids = Vec::new();
        for g in 0..plan.groups(id) {
            let group = stable_ordinal(groups, EntityKind::SignalGroup, &Signal::group_key(id, g))?;
            require(number(groups.row(group).ok_or(Failure::Stale)?, 3)? == controller_id)?;
            group_ids.push(group);
        }
        let mut owned = ordinals(controller, 5)?;
        owned.sort_unstable();
        let mut expected_groups = group_ids.clone();
        expected_groups.sort_unstable();
        require(
            time(controller, 3)? == u64::from(timing.offset_ms)
                && time(controller, 4)? == plan.cycle_ms(id)
                && owned == expected_groups,
        )?;
        let order = ordinals(controller, 6)?;
        require(order.len() == 3 * group_ids.len())?;
        for (n, phase) in order.into_iter().enumerate() {
            let row = phases.row(phase).ok_or(Failure::Stale)?;
            require(
                number(row, 3)? == controller_id
                    && time(row, 4)? == u64::from(timing.phases_ms[n % 3]),
            )?;
            let mut seen = std::collections::BTreeSet::new();
            for state in records(row, 5)? {
                let g = number(state, 1)?;
                let expected = if g == group_ids[n / 3] {
                    [2, 1, 0][n % 3]
                } else {
                    0
                };
                require(
                    owned.binary_search(&g).is_ok()
                        && seen.insert(g)
                        && number(state, 2)? == expected,
                )?;
            }
            require(seen.len() == group_ids.len())?;
        }
        by_controller.push(group_ids);
    }
    Ok(by_controller)
}

fn stable_ordinal(
    table: Table<'_>,
    kind: laneflow_static_contract::EntityKind,
    key: &str,
) -> Result<u32> {
    let id =
        crate::derive_canonical_stable_id_v1(kind, DOCUMENT, key).map_err(|_| Failure::Stale)?;
    let row = table
        .rows()
        .find(|&r| matches!(field(r,2),Ok(V::StableId128(got)) if got==id))
        .ok_or(Failure::Stale)?;
    number(row, 1)
}

fn policies(
    j: &Junction,
    p: &Protection,
    streams: &[u32],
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
    let mut expected = std::collections::BTreeMap::new();
    let indices = streams
        .iter()
        .enumerate()
        .map(|(i, &id)| (id, i))
        .collect::<std::collections::BTreeMap<_, _>>();
    for r in rules.rows() {
        let id = number(r, 3)?;
        let flow = &p.flows[*indices.get(&id).ok_or(Failure::Stale)?];
        require(
            ids.insert(id)
                && r.field_by_tag(4).is_none()
                && matches!(field(r,5)?,V::I32(x) if x==flow.priority),
        )?;
        let mut targets = flow.targets.iter().map(|&t| streams[t]).collect::<Vec<_>>();
        let mut actual = ordinals(r, 6)?;
        actual.sort_unstable();
        targets.sort_unstable();
        require(actual == targets)?;
        if let Some(key) = flow.gap() {
            require(matches!(field(r,7)?,V::Utf8(x) if x==key))?;
            expected.insert(key, j.gap(flow.path).map(u64::from));
        } else {
            require(r.field_by_tag(7).is_none())?;
        }
    }
    require(ids.len() == streams.len())?;
    for gap in gaps.rows() {
        let V::Utf8(key) = field(gap, 2)? else {
            return Err(Failure::Stale);
        };
        require(expected.remove(key) == Some([time(gap, 4)?, time(gap, 5)?, time(gap, 6)?]))?;
    }
    require(expected.is_empty())?;
    Ok(())
}
