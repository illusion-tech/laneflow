//! 一段横移内车体扫过的两侧物理边范围。
use super::*;
use crate::StationCandidates;

/// 从源侧到目标侧的整段扫过外包和实际工作量。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HandoffSweepReport {
    /// `None` 表示整段已证该侧分离。非空范围可用于阻挡，并不证明其内任何
    /// 特定位置有车。整段或任一侧无法完整投影时返回错误。
    pub sides: Result<[Option<StationCandidates>; 2], Failure>,
    /// 包括绑定、分段、姿态、车身投影和边链映射。
    pub work: u32,
}

/// 本拍位置到候选终点的持续预约和用于道路限速的源侧车身扫过。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HandoffRemainingReport {
    /// 两侧持续保护，工作计数包括源侧车身扫过的边映射。
    pub protection: HandoffSweepReport,
    /// 仅在保护求证成功时有效。空表示已证整段余程不再触及源侧。
    pub source_sweep: Option<StationCandidates>,
}

/// 一次完整横移的源侧连续扫过分段。与原查询、方向、车身及修订一起使用。
/// 局部查询只读该证明，不按新的起点重新决定源侧释放时机。
pub struct HandoffSweepPlan {
    query: HandoffQuery,
    window: HandoffWindow,
    body: BodyEnvelope,
    source: Vec<SourceSpan>,
}

struct SourceSpan {
    end_nm: u64,
    suffix: I,
    from_rear: I,
}

// 每段的后轴由参考线沿水平法向偏移，唯一投影的参数等于构造站位。
// 只裁首段的后缘，后续分段的全部外包继续保留，不能假定整车站位随时单调。
fn remaining_source(
    rows: &[SourceSpan],
    start: u64,
    end: u64,
    offset: u64,
    work: &mut Work,
) -> Result<Option<I>, Failure> {
    let first = partition(rows, |span| span.end_nm < offset, work)?;
    let Some(row) = rows.get(first) else {
        return Ok(None);
    };
    if offset == 0 || !row.from_rear.finite() {
        return Ok(Some(row.suffix));
    }
    work.charge()?;
    // 纳米整数转浮点时始终向外取整，跨过 2^53 也不能令释放界回退。
    let rear_nm = if start < end {
        start + offset
    } else {
        start - offset
    } as f64;
    let limit = I::rounded(rear_nm, rear_nm) / I::point(1e9) + row.from_rear;
    let mut range = row.suffix;
    if start < end {
        range.lo = range.lo.max(limit.lo);
    } else {
        range.hi = range.hi.min(limit.hi);
    }
    let head = (range.lo <= range.hi).then_some(range);
    let rest = rows.get(first + 1).map(|next| next.suffix);
    Ok(match (head, rest) {
        (Some(a), Some(b)) => Some(a.hull(b)),
        _ => head.or(rest),
    })
}

enum Sweep<'a> {
    Independent,
    Prepare(&'a mut Vec<SourceSpan>),
    Remaining(&'a [SourceSpan], &'a mut Option<StationCandidates>),
    Movement(&'a [SourceSpan]),
}

fn motion_regions(
    c: &Candidate<'_, '_>,
    bound: &Bound,
    shape: BodyEnvelope,
    motion: &Motion,
    work: &mut Work,
) -> Result<[Option<footprint::StationRegion>; 2], Failure> {
    let pose = c.pose(motion, work)?;
    let coords = shape.ranges();
    footprint::within_outer(c, bound, &pose, coords, None, work)?;
    let regions = footprint::body_regions(c, bound, &pose, coords, work)?;
    let rear = c.surface.project([pose.rear[0], pose.rear[2]], work)?;
    let mut sides = [None; 2];
    for (side, coords) in sides.iter_mut().zip(regions) {
        if let Some(coords) = coords {
            *side = Some(footprint::station_enclosure(c, &pose, coords, rear, work)?);
        }
    }
    Ok(sides)
}

fn visit(
    c: &Candidate<'_, '_>,
    bound: &Bound,
    shape: BodyEnvelope,
    range: [u64; 2],
    depth: u8,
    work: &mut Work,
    sweep: &mut Sweep<'_>,
) -> Result<[Option<I>; 2], Failure> {
    enum Span {
        Enclosed([Option<footprint::StationRegion>; 2]),
        Join(u64),
    }
    work.charge()?;
    let result = c
        .trace
        .piece(&c.surface, range, work)
        .and_then(|p| match p {
            Piece::Motion(motion) => {
                motion_regions(c, bound, shape, &motion, work).map(Span::Enclosed)
            }
            Piece::Join {
                at, smooth: true, ..
            } => Ok(Span::Join(at)),
            Piece::Join { .. } => Err(Failure::SteeringSeam),
        });
    let (mid, depth) = match result {
        Ok(Span::Enclosed(sides)) => {
            if let Sweep::Prepare(rows) = sweep
                && let Some(source) = sides[0]
            {
                work.charge()?;
                rows.try_reserve(1).map_err(|_| Failure::Unavailable)?;
                rows.push(SourceSpan {
                    end_nm: range[1],
                    suffix: source.station,
                    from_rear: source.from_rear,
                });
            }
            return Ok(sides.map(|side| side.map(|s| s.station)));
        }
        Ok(Span::Join(mid)) => (mid, depth),
        Err(Failure::Boundary | Failure::Pose | Failure::Projection)
            if depth < 20 && range[1] - range[0] > 1 =>
        {
            (range[0] + (range[1] - range[0]) / 2, depth + 1)
        }
        Err(failure) => return Err(failure),
    };
    let left = visit(c, bound, shape, [range[0], mid], depth, work, sweep)?;
    let right = visit(c, bound, shape, [mid, range[1]], depth, work, sweep)?;
    Ok(std::array::from_fn(|i| match (left[i], right[i]) {
        (Some(a), Some(b)) => Some(a.hull(b)),
        (a, b) => a.or(b),
    }))
}

impl SharedNetworkRevision {
    /// 在数值递增的后轴站位闭区间上连续包住整车。车头交接、车尾清空及与共边
    /// 的可能相切均计入扫过。外包可以跨越源侧和目标侧各自的切点，每侧按行驶
    /// 方向最多返回八条边。定位拍末车身及严格侧别使用 [`Self::handoff_footprint`]。
    #[must_use]
    pub fn handoff_swept_occupancy(
        &self,
        q: &HandoffQuery,
        window: HandoffWindow,
        body: BodyEnvelope,
        rear: HandoffStationRange,
        work_limit: u32,
    ) -> HandoffSweepReport {
        self.swept(q, window, body, rear, work_limit, Sweep::Independent)
    }

    /// 以一次完整扫过同时构造可重放的源侧证明。仅在报告成功时返回计划。
    /// 分段记录和后缀合并计入同一次扫过预算。
    #[must_use]
    pub fn prepare_handoff_sweep(
        &self,
        q: &HandoffQuery,
        window: HandoffWindow,
        body: BodyEnvelope,
        work_limit: u32,
    ) -> (HandoffSweepReport, Option<HandoffSweepPlan>) {
        let Some(rear) = q.rear_range() else {
            return (
                HandoffSweepReport {
                    sides: Err(Failure::InvalidInput),
                    work: 0,
                },
                None,
            );
        };
        let mut source = Vec::new();
        let report = self.swept(
            q,
            window,
            body,
            rear,
            work_limit,
            Sweep::Prepare(&mut source),
        );
        let plan = report.sides.is_ok().then_some(HandoffSweepPlan {
            query: *q,
            window,
            body,
            source,
        });
        (report, plan)
    }

    fn swept(
        &self,
        q: &HandoffQuery,
        window: HandoffWindow,
        body: BodyEnvelope,
        rear: HandoffStationRange,
        work_limit: u32,
        mut sweep: Sweep<'_>,
    ) -> HandoffSweepReport {
        let mut work = Work::new(work_limit.min(SWEEP_WORK_LIMIT));
        let run = || {
            let offsets = body_side::body_offsets(q, body, rear.0)?;
            let bound = bind(self, q, window, &mut work)?;
            let query = bound.query(q);
            let c = Candidate::bind(self, &query, &mut work)?;
            let mut stations = visit(&c, &bound, body, offsets, 0, &mut work, &mut sweep)?;
            let raw_source = stations[0];
            let remaining = matches!(sweep, Sweep::Remaining(..));
            match &mut sweep {
                Sweep::Independent => {}
                Sweep::Prepare(rows) => {
                    let mut suffix: Option<I> = None;
                    for row in rows.iter_mut().rev() {
                        work.charge()?;
                        if let Some(rest) = suffix {
                            row.suffix = row.suffix.hull(rest);
                        }
                        suffix = Some(row.suffix);
                    }
                }
                Sweep::Remaining(rows, _) | Sweep::Movement(rows) => {
                    // 闭区间相切仍受保护。余段沿用授权时的后缀，单拍与前视
                    // 再取交集，不能把整段预约当成本拍实际扫过。
                    let [start, end] = q.stations_nm()?;
                    let guard = remaining_source(rows, start, end, offsets[0], &mut work)?;
                    stations[0] = if remaining {
                        guard
                    } else {
                        stations[0]
                            .zip(guard)
                            .and_then(|(part, held)| part.intersect(held))
                    };
                }
            }
            let mut sides = [None, None];
            for (i, station) in stations.into_iter().enumerate() {
                if let Some(s) = station {
                    sides[i] = Some(footprint::map_side(self, q, &bound, i, s, &mut work)?);
                }
            }
            if let Sweep::Remaining(_, source) = sweep {
                // 道路限速只看余程车身可能触及的边。额外留给进入者的预约
                // 可以更久，不能用它延长本车在源车道上的限速。
                *source = if raw_source == stations[0] {
                    sides[0].clone()
                } else {
                    raw_source
                        .map(|s| footprint::map_side(self, q, &bound, 0, s, &mut work))
                        .transpose()?
                };
            }
            Ok(sides)
        };
        let sides = run();
        HandoffSweepReport {
            sides,
            work: work.used,
        }
    }
}

impl HandoffSweepPlan {
    /// 计划自身之外，从完整扫过保留的分段容量字节数。
    #[must_use]
    pub fn retained_bytes(&self) -> usize {
        self.source.capacity() * std::mem::size_of::<SourceSpan>()
    }

    /// 从当前后轴范围到候选终点的持续保护。仅释放已证明不再触及的源侧空间。
    #[must_use]
    pub fn remaining(
        &self,
        network: &SharedNetworkRevision,
        rear: HandoffStationRange,
        limit: u32,
    ) -> HandoffRemainingReport {
        let end = self.query.rear_stations_mm[1] * NM_PER_MM;
        let mut source_sweep = None;
        let protection = network.swept(
            &self.query,
            self.window,
            self.body,
            rear.hull(HandoffStationRange([end; 2])),
            limit,
            Sweep::Remaining(&self.source, &mut source_sweep),
        );
        HandoffRemainingReport {
            protection,
            source_sweep,
        }
    }

    /// 单拍或前视的连续扫过。与同一授权的源侧剩余证明取交集。
    #[must_use]
    pub fn movement(
        &self,
        network: &SharedNetworkRevision,
        rear: HandoffStationRange,
        limit: u32,
    ) -> HandoffSweepReport {
        network.swept(
            &self.query,
            self.window,
            self.body,
            rear,
            limit,
            Sweep::Movement(&self.source),
        )
    }
}
