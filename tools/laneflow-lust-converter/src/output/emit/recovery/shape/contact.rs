//! 在同一对机动的接缝两侧核对既有交会，并为每条内边求共同的站位对应。
use super::*;
use crate::output::report::ContactWitness;
use proximity::{MeetingKind, Rejection, SingleContact};

mod correspondence;
#[cfg(test)]
mod tests;

type Checked<T> = std::result::Result<T, Rejection>;

#[derive(Debug)]
pub(super) enum CheckError<'a> {
    Initial(Rejection),
    Continuation([&'a str; 2], Rejection),
}

impl From<Rejection> for CheckError<'_> {
    fn from(error: Rejection) -> Self {
        Self::Initial(error)
    }
}

impl<'a> CheckError<'a> {
    pub(super) fn neighbor_error(
        self,
        initial: [&'a str; 2],
        context: &Context<'_>,
        branches: &branches::Branches<'_>,
        remaining: &mut usize,
    ) -> Error {
        let (ids, error) = match self {
            Self::Initial(error) => (initial, error),
            Self::Continuation(ids, error) => (ids, error),
        };
        branches.neighbor_error(ids, ids.map(|id| &context.traces[id]), error, remaining)
    }
}

/// 外边只取接触的一端；内部车道的全部使用方都参与。
fn owner<'a>(paths: &'a [ManeuverPath], id: &str, ends: [bool; 2]) -> Checked<&'a ManeuverPath> {
    let mut users = paths.iter().filter(|p| {
        p.internal_edge_ids.iter().any(|lane| lane == id)
            || ends[0] && p.exit_edge_id == id
            || ends[1] && p.entry_edge_id == id
    });
    let path = users.next().ok_or(Rejection::Unproven)?;
    if users.next().is_some() || path_edges(path).filter(|&lane| lane == id).count() != 1 {
        return Err(Rejection::Unproven);
    }
    Ok(path)
}

pub(super) struct Context<'a> {
    pub local: &'a [ManeuverPath],
    pub full: &'a [ManeuverPath],
    pub traces: &'a BTreeMap<&'a str, Trace>,
    pub shared: &'a HashSet<&'a str>,
}

impl<'a> Context<'a> {
    fn path(
        &self,
        lane: &str,
        ends: [bool; 2],
        remaining: &mut usize,
    ) -> Checked<&'a ManeuverPath> {
        *remaining = remaining
            .checked_sub(self.full.len())
            .and_then(|n| n.checked_sub(self.local.len()))
            .ok_or(Rejection::Budget)?;
        let source = owner(self.full, lane, ends)?;
        let local = owner(self.local, lane, ends)?;
        if source.id != local.id || !path_edges(source).eq(path_edges(local)) {
            return Err(Rejection::Unproven);
        }
        Ok(source)
    }

    fn trace(&self, id: &str) -> Checked<&Trace> {
        if self.shared.contains(id) {
            return Err(Rejection::Unproven);
        }
        self.traces.get(id).ok_or(Rejection::Unproven)
    }

    fn side(
        &self,
        lane: &'a str,
        ends: [bool; 2],
        remaining: &mut usize,
    ) -> Checked<(&'a ManeuverPath, Vec<&'a str>)> {
        let path = self.path(lane, ends, remaining)?;
        let step = match ends {
            [false, false] => return Ok((path, vec![lane])),
            [true, false] => -1,
            [false, true] => 1,
            _ => return Err(Rejection::Unproven),
        };
        let next = path_edges(path)
            .position(|id| id == lane)
            .and_then(|i| i.checked_add_signed(step))
            .and_then(|i| path_edges(path).nth(i))
            .ok_or(Rejection::Unproven)?;
        if self.path(next, [ends[1], ends[0]], remaining)?.id != path.id {
            return Err(Rejection::Unproven);
        }
        let (a, b) = if step == 1 {
            (lane, next)
        } else {
            (next, lane)
        };
        let (a, b) = (self.trace(a)?, self.trace(b)?);
        if a.width_m != b.width_m
            || a.source.last() != b.source.first()
            || a.published.last() != b.published.first()
        {
            return Err(Rejection::Unproven);
        }
        Ok((path, vec![lane, next]))
    }

    fn survey(&self, ids: [&str; 2], remaining: &mut usize) -> Checked<SingleContact> {
        if ids[0] == ids[1] {
            return Err(Rejection::Unproven);
        }
        proximity::single_contact(
            [self.trace(ids[0])?.view(), self.trace(ids[1])?.view()],
            remaining,
        )
    }

    /// 对已经通过路幅核对的邻边补查站位约束。共享走廊只允许直接接续，
    /// 且必须证明两轴均按接点径向距离核对，均不需要添加投影界。
    fn projection(&self, ids: [&str; 2], remaining: &mut usize) -> Checked<SingleContact> {
        let [lane, other] = ids;
        if !self.shared.contains(other) {
            return self.survey(ids, remaining);
        }
        let a = self.trace(lane)?;
        let b = self.traces.get(other).ok_or(Rejection::Unproven)?;
        if a.external_length_m.is_some() || b.external_length_m.is_none() {
            return Err(Rejection::Unproven);
        }
        let area = proximity::single_contact([a.view(), b.view()], remaining)?;
        let event = area.meeting.ok_or(Rejection::Unproven)?;
        if event.kind != MeetingKind::Join
            || event.source != event.published
            || !(0..2).all(|axis| correspondence::radial_coverage(&area, axis))
        {
            return Err(Rejection::Unproven);
        }
        let path = self.path(lane, [false, false], remaining)?;
        let (end, port) = if event.source == [0., 1.] {
            (path.internal_edge_ids.first(), &path.entry_edge_id)
        } else {
            (path.internal_edge_ids.last(), &path.exit_edge_id)
        };
        if end.map(String::as_str) != Some(lane) || port != other {
            return Err(Rejection::Unproven);
        }
        Ok(area)
    }
}

#[derive(Default)]
pub(super) struct Contacts {
    projections: BTreeMap<String, correspondence::Limits>,
}

impl Contacts {
    fn add(&mut self, ids: [&str; 2], area: &SingleContact) {
        for i in [0, 1] {
            self.projections
                .entry(ids[i].into())
                .or_default()
                .add(area, i);
        }
    }

    pub(super) fn check<'a>(
        &mut self,
        ids: [&'a str; 2],
        context: &Context<'a>,
        remaining: &mut usize,
    ) -> std::result::Result<(proximity::Comparison, Option<Box<ContactWitness>>), CheckError<'a>>
    {
        let root = context.survey(ids, remaining)?;
        self.add(ids, &root);
        let check = proximity::Comparison {
            source_clearance_m: root.clearance[0],
            published_clearance_m: root.clearance[1],
            meetings: root.meeting.into_iter().collect(),
        };
        if root.meeting.is_some() {
            for id in ids {
                if context.trace(id)?.external_length_m.is_none() {
                    context.path(id, [false, false], remaining)?;
                }
            }
            return Ok((check, None));
        }
        let (a, left) = context.side(ids[0], root.ends[0], remaining)?;
        let (b, right) = context.side(ids[1], root.ends[1], remaining)?;
        if a.id == b.id {
            return Err(Rejection::Unproven.into());
        }
        // 每侧至多跨一个端点。穷尽至多四个单域，逐个验证公共边界。
        // 等宽且接点一致，故面对同一对侧车道时，接缝上的接触集合完全相同。
        let mut marker = None;
        for &x in &left {
            for &y in &right {
                let pair = [x, y];
                if pair == ids {
                    continue;
                }
                let area = context
                    .survey(pair, remaining)
                    .map_err(|err| CheckError::Continuation(pair, err))?;
                for i in [0, 1] {
                    let mut required = root.ends[i];
                    if pair[i] != ids[i] {
                        required.reverse();
                    }
                    // 无交点域的每个出口都须已覆盖；到达交会域后停止。
                    if area.meeting.is_none() && area.ends[i] != required
                        || required
                            .into_iter()
                            .zip(area.ends[i])
                            .any(|(need, hit)| need && !hit)
                    {
                        return Err(Rejection::Unproven.into());
                    }
                }
                self.add(pair, &area);
                if let Some(event) = area.meeting {
                    let matches = match event.kind {
                        MeetingKind::Join => false,
                        MeetingKind::Split => {
                            a.entry_edge_id == b.entry_edge_id
                                && a.internal_edge_ids.first().is_some_and(|id| id == x)
                                && b.internal_edge_ids.first().is_some_and(|id| id == y)
                        }
                        MeetingKind::Merge => {
                            a.exit_edge_id == b.exit_edge_id
                                && a.internal_edge_ids.last().is_some_and(|id| id == x)
                                && b.internal_edge_ids.last().is_some_and(|id| id == y)
                        }
                        // 后续由 meetings::Check 核对完整使用方与来源请求。
                        MeetingKind::Crossing => {
                            a.internal_edge_ids.iter().any(|id| id == x)
                                && b.internal_edge_ids.iter().any(|id| id == y)
                        }
                    };
                    if !matches || marker.is_some() {
                        return Err(Rejection::Unproven.into());
                    }
                    marker = Some((pair.map(str::to_owned), event));
                }
            }
        }
        let (edges, meeting) = marker.ok_or(Rejection::Unproven)?;
        Ok((
            check,
            Some(Box::new(ContactWitness {
                paths: [a.id.clone(), b.id.clone()],
                lanes: [left, right].map(|side| side.into_iter().map(str::to_owned).collect()),
                edges,
                meeting,
            })),
        ))
    }

    pub(super) fn finish(
        mut self,
        context: &Context,
        reports: &mut BTreeMap<String, Box<ShapeReadback>>,
        budgets: &mut BTreeMap<String, usize>,
        require_neighbors: impl FnOnce(&BTreeSet<String>) -> Result<()>,
    ) -> Result<()> {
        let adjusted: BTreeSet<_> = self
            .projections
            .iter()
            .filter(|(_, p)| p.needs_map())
            .map(|(id, _)| id.clone())
            .collect();
        if adjusted.is_empty() {
            return Ok(());
        }
        require_neighbors(&adjusted)?;
        // 同一内边与其他变更边之间已通过的投影也必须被同一对应覆盖。
        for (a, q) in reports.iter() {
            let work = budgets.get_mut(a).expect("checked lane");
            for (b, n) in &q.neighbors {
                if !(adjusted.contains(a) || adjusted.contains(b))
                    || n.source_clearance_m > 0. && n.published_clearance_m > 0.
                {
                    continue;
                }
                let ids = [a.as_str(), b.as_str()];
                let area = context
                    .projection(ids, work)
                    .map_err(|e| mismatch(a, &format!("contact with {b}: {e:?}")))?;
                self.add(ids, &area);
            }
        }
        // 固定内边的站位对应也会移动它与其他固定边的接触投影。
        // 前一轮的恢复报告没有这些边对。将它们补入同一份对应，
        // 使用该内边自己的额度，不向邻边签发单独的站位对应。
        for id in &adjusted {
            let lane = &context.traces[id.as_str()];
            let work = budgets.entry(id.clone()).or_insert(GEOMETRY_BUDGET);
            for (&other, neighbor) in context.traces {
                if other == id
                    || reports.contains_key(other)
                    || !lane.bounds.intersects(neighbor.bounds)
                {
                    continue;
                }
                if reports
                    .get(id)
                    .is_some_and(|q| q.neighbors.contains_key(other))
                {
                    continue;
                }
                let ids = [id.as_str(), other];
                let fail = |e| mismatch(id, &format!("contact with {other}: {e:?}"));
                // 排除来源与读回都确定分离的边对。其余必须证明接触域，
                // 不能用中心线交会是否维持来替代。
                match proximity::pair(lane.view(), neighbor.view(), work) {
                    Ok(c) if c.source_clearance_m > 0. && c.published_clearance_m > 0. => continue,
                    Ok(_) | Err(Rejection::NewOverlap | Rejection::Unproven) => {}
                    Err(e) => return Err(fail(e)),
                }
                let area = context.projection(ids, work).map_err(fail)?;
                self.projections
                    .get_mut(id)
                    .expect("adjusted lane")
                    .add(&area, 0);
            }
        }
        for id in adjusted {
            let map = self
                .projections
                .remove(&id)
                .expect("adjusted lane")
                .fit(&context.traces[id.as_str()])
                .map_err(|e| mismatch(&id, &format!("contact correspondence: {e:?}")))?;
            for (lane, q) in reports.iter_mut() {
                if *lane == id
                    || q.neighbors.contains_key(&id)
                    || q.neighbors.values().any(|n| {
                        n.continuation
                            .as_ref()
                            .is_some_and(|c| c.lanes.iter().any(|side| side.contains(&id)))
                    })
                {
                    q.contact_maps.insert(id.clone(), map.clone());
                }
            }
        }
        Ok(())
    }
}
