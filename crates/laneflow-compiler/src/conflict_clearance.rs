//! 以道路允许的最长车体核对冲突门后至下一道门的净空。
//! 只在外部边末端分支。路口内部沿选定机动逐边走，不能串接另一条路径。
use crate::ledger::{BoundedVec, Ledger, LedgerStage, PassLabel, Plan};
use crate::lir::{LirFreezeOutput, LirPathAnchorReference, LirUnitStorage};
use crate::mir::MirUnit;
use crate::{
    CompilationUnit, CompileLimitDimension, Diagnostic, DiagnosticBundle,
    OperationResourceDimension,
};
use laneflow_static_contract::{LaneEdgeOrdinal, ManeuverGateOrdinal};

const PASS: PassLabel = PassLabel::new(LedgerStage::CompilePipeline, "conflict-gate-clearance");
const NONE: usize = usize::MAX;

#[derive(Clone, Copy)]
struct Distance {
    remaining_mm: u64,
    length_mm: u32,
}

impl Distance {
    // remaining = L + 已知最小上限 - 已走距离。等号即满足。
    fn restrict(&mut self, limit: u32) {
        let next = self.length_mm.min(limit);
        self.remaining_mm = self
            .remaining_mm
            .saturating_sub(u64::from(self.length_mm - next));
        self.length_mm = next;
    }
    fn cross(&mut self, lir: &LirUnitStorage, edge: LaneEdgeOrdinal) {
        let row = &lir.lane_edges[edge.index()];
        self.restrict(row.design_vehicle.length_mm);
        self.remaining_mm = self.remaining_mm.saturating_sub(u64::from(row.length_mm));
    }
}

struct Frame {
    edge: LaneEdgeOrdinal,
    distance: Distance,
    ordinary: core::ops::Range<usize>,
    path: usize,
}

struct Work {
    limit: u64,
    used: u64,
}

impl Work {
    fn charge(&mut self) -> Result<(), DiagnosticBundle> {
        self.used += 1;
        if self.used > self.limit {
            return Err(DiagnosticBundle::single(
                Diagnostic::compile_limit_exceeded(
                    CompileLimitDimension::ConflictClearanceWorkUnits,
                    self.limit,
                    self.used,
                ),
            ));
        }
        Ok(())
    }
}

pub(crate) fn verify(
    unit: &CompilationUnit,
    mir: &MirUnit,
    frozen: &LirFreezeOutput,
    ledger: &Ledger,
) -> Result<(), DiagnosticBundle> {
    let lir = &*frozen.lir;
    if lir.conflict_passages.is_empty() {
        return Ok(());
    }
    let n = lir.lane_edges.len();
    let paths = lir.maneuver_paths.len();
    let pass = ledger.admit_pass(
        PASS,
        Plan::ZERO
            .array::<bool>(n)
            .array::<bool>(lir.lane_edge_successors.len())
            .array::<usize>(n)
            .array::<usize>(paths)
            .array::<Frame>(n)
            .array::<u64>(lir.maneuver_gates.len()),
    )?;
    let mut work = Work {
        limit: unit
            .limits
            .operation_budget()
            .get(OperationResourceDimension::ConflictClearanceWorkUnits),
        used: 0,
    };
    let mut blocked = pass.vec(n)?;
    blocked.resize(n, false)?;
    for internal in &lir.junction_internal_edges {
        blocked[internal.edge.index()] = true;
    }
    let mut first = pass.vec(n)?;
    first.resize(n, NONE)?;
    let mut next = pass.vec(paths)?;
    next.resize(paths, NONE)?;
    // 零内部边机动的显式连接只用于支撑该机动。路线登记时没有绕过机动的普通走法。
    let mut on_path = pass.vec(lir.lane_edge_successors.len())?;
    on_path.resize(lir.lane_edge_successors.len(), false)?;
    for (index, path) in lir.maneuver_paths.iter().enumerate().rev() {
        let edges = &lir.maneuver_path_edges[path.edges.as_usize_range()];
        let entry = edges[0].index();
        if let [_, exit] = edges {
            let slots = lir.lane_edges[entry].successors.as_usize_range();
            let offset = lir.lane_edge_successors[slots.clone()]
                .binary_search(exit)
                .expect("HIR requires an explicit successor for a two-edge maneuver");
            on_path[slots.start + offset] = true;
        }
        next[index] = first[entry];
        first[entry] = index;
    }

    let mut farthest = pass.vec(lir.maneuver_gates.len())?;
    farthest.resize(lir.maneuver_gates.len(), 0u64)?;
    for passage in &lir.conflict_passages {
        work.charge()?;
        let gate = &lir.maneuver_gates[passage.admission_gate.index()];
        let path = &lir.maneuver_paths[gate.maneuver_path.index()];
        let edges = &lir.maneuver_path_edges[path.edges.as_usize_range()];
        let end = match passage.exit.reference {
            LirPathAnchorReference::Gate(other) => {
                lir.maneuver_gates[other.index()].transition_index + 1
            }
            LirPathAnchorReference::EdgeBoundary(index) => index,
            LirPathAnchorReference::Interior { path_edge_index } => path_edge_index,
        };
        let mut length = u64::from(passage.exit.progress_mm.unwrap_or(0));
        for edge in &edges[gate.transition_index as usize + 1..end as usize] {
            work.charge()?;
            length += u64::from(lir.lane_edges[edge.index()].length_mm);
        }
        let clear = &mut farthest[passage.admission_gate.index()];
        *clear = (*clear).max(length);
    }

    let mut search = Search {
        frozen,
        mir,
        lir,
        work,
        blocked,
        on_path,
        first,
        next,
        stack: pass.vec(n)?,
    };
    for gate in &lir.maneuver_gates {
        let clear = farthest[gate.ordinal.index()];
        if clear == 0 {
            continue;
        }
        let path = gate.maneuver_path.index();
        let length_mm = lir.maneuver_paths[path].design_vehicle.length_mm;
        let distance = Distance {
            remaining_mm: clear + u64::from(length_mm),
            length_mm,
        };
        search.follow_path(
            gate.ordinal,
            distance,
            path,
            gate.transition_index as usize + 1,
        )?;
        search.walk(gate.ordinal)?;
    }
    drop(search);
    drop(farthest);
    pass.finish(0)?;
    Ok(())
}

struct Search<'a> {
    frozen: &'a LirFreezeOutput,
    mir: &'a MirUnit,
    lir: &'a LirUnitStorage,
    work: Work,
    blocked: BoundedVec<bool>,
    on_path: BoundedVec<bool>,
    first: BoundedVec<usize>,
    next: BoundedVec<usize>,
    stack: BoundedVec<Frame>,
}

impl Search<'_> {
    fn visit(&mut self, distance: Distance, edge: LaneEdgeOrdinal) -> Result<(), DiagnosticBundle> {
        // 同一走法中绕回去只会增加已走距离、降低上限。不同分支回到这里仍须各自检查。
        if distance.remaining_mm != 0 && !self.blocked[edge.index()] {
            self.blocked[edge.index()] = true;
            self.stack.push(Frame {
                edge,
                distance,
                ordinary: self.lir.lane_edges[edge.index()]
                    .successors
                    .as_usize_range(),
                path: self.first[edge.index()],
            })?;
        }
        Ok(())
    }

    fn walk(&mut self, origin: ManeuverGateOrdinal) -> Result<(), DiagnosticBundle> {
        while let Some(frame) = self.stack.last_mut() {
            self.work.charge()?;
            let mut distance = frame.distance;
            if let Some(slot) = frame.ordinary.next() {
                let edge = self.lir.lane_edge_successors[slot];
                if !self.on_path[slot] && !self.blocked[edge.index()] {
                    distance.cross(self.lir, edge);
                    self.visit(distance, edge)?;
                }
            } else if frame.path != NONE {
                let path = frame.path;
                frame.path = self.next[path];
                self.follow_path(origin, distance, path, 0)?;
            } else {
                self.blocked[frame.edge.index()] = false;
                self.stack.pop();
            }
        }
        Ok(())
    }

    fn follow_path(
        &mut self,
        origin: ManeuverGateOrdinal,
        mut distance: Distance,
        path: usize,
        start: usize,
    ) -> Result<(), DiagnosticBundle> {
        let row = &self.lir.maneuver_paths[path];
        let edges = &self.lir.maneuver_path_edges[row.edges.as_usize_range()];
        let mut stop = None;
        for &ordinal in &self.lir.maneuver_path_gates[row.maneuver_gates.as_usize_range()] {
            self.work.charge()?;
            let at = self.lir.maneuver_gates[ordinal.index()].transition_index as usize;
            if at >= start && stop.is_none_or(|(best, _)| at < best) {
                stop = Some((at, ordinal));
            }
        }
        // 从上一条路到进口边末端时，这条机动尚未驶入。若此处恰有门，不能借用门后的上限。
        if !matches!(stop, Some((0, _))) {
            distance.restrict(row.design_vehicle.length_mm);
        }
        let end = stop.map_or(edges.len(), |(at, _)| at + 1);
        for &edge in &edges[start.max(1)..end] {
            self.work.charge()?;
            distance.cross(self.lir, edge);
            if distance.remaining_mm == 0 {
                return Ok(());
            }
        }
        if let Some((_, target)) = stop {
            if distance.remaining_mm == 0 {
                return Ok(());
            }
            let gate = |at: ManeuverGateOrdinal| {
                &self.mir.maneuver_gates
                    [self.frozen.maneuver_gates.stage_keys_in_lir_order()[at.index()].index()]
            };
            let (from, to) = (gate(origin), gate(target));
            let field = format!(
                "conflictClearance({:?} -> {:?}, missing={} mm)",
                from.stable_id, to.stable_id, distance.remaining_mm
            );
            return Err(DiagnosticBundle::single(
                Diagnostic::invalid_design_vehicle(
                    &from.stable_key,
                    &field,
                    from.source_span.clone(),
                )
                .with_related_location(to.source_span.clone()),
            ));
        }
        self.visit(distance, edges[edges.len() - 1])
    }
}
