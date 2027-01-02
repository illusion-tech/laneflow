//! 编制分析专用的查询范围。原始轨迹与路面表始终按整程绑定。
use super::{
    BodyEnvelope, Candidate, Failure, GeometryReport, MeasurementBudget, NM_PER_MM, SteeringLimits,
    SweepOutcome, TrackOutcome, TrackQuery, Work, surface::Horizontal,
};

/// 同一原始轨迹上的闭区间。只限定本次计算，不能代替整程准入检查。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GeometryWindow {
    /// 从完整行程起点起算的参数区间，沿行驶方向递增。
    pub travel_mm: [u64; 2],
    /// 全局站位递增的求根范围。被裁去的同层范围仍须排除。
    pub projection_mm: [u64; 2],
}

/// 同一水平位置有两处可区分的同层投影。两处均已计入发布误差。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProjectionConflict {
    /// 被查水平位置的 x、z 闭区间（米）。
    pub point_xz_m: [[f64; 2]; 2],
    /// 两个互不相交的全局站位区间（米）。
    pub stations_m: [[f64; 2]; 2],
}

/// 当前窗的局部求根记录。只有通过的求值才可参与连续覆盖。
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct ProjectionAudit {
    /// 使用较小范围成功求根的次数。
    pub verified: u32,
    /// 由残差或单调性证明没有根的窗外闭区间数。
    pub discarded: u32,
    /// 首次无法排除的窗外全局站位段（纳米）。只记录尝试，后续可细分输入闭盒再证。
    pub first_unexcluded_nm: Option<[u64; 2]>,
    /// 直接用于排除窗外区间与核实多根的工作数，已计入查询。
    pub outside_work: u32,
    /// 首个具有两个合法站位的查询位置。求界不足时没有此见证。
    pub conflict: Option<ProjectionConflict>,
}

pub(super) struct Scope {
    pub window: GeometryWindow,
    pub audit: ProjectionAudit,
    pub suspect: Option<Horizontal>,
}

impl Scope {
    pub fn validate(&self, q: &TrackQuery<'_>) -> Result<(), Failure> {
        let [lo, hi] = self.window.travel_mm;
        let [a, b] = self.window.projection_mm;
        if lo > hi
            || hi > q.trace.length_mm()
            || a >= b
            || a < q.station_window_mm[0]
            || b > q.station_window_mm[1]
            || b > u64::MAX / NM_PER_MM
            || hi > u64::MAX / NM_PER_MM
        {
            return Err(Failure::InvalidInput);
        }
        Ok(())
    }
}

impl Work<'_> {
    pub(super) fn travel_mm(&self, q: &TrackQuery<'_>) -> [u64; 2] {
        self.scope
            .as_ref()
            .map_or([0, q.trace.length_mm()], |s| s.window.travel_mm)
    }

    pub(super) fn end_nm(&self, end: u64) -> u64 {
        self.scope
            .as_ref()
            .map_or(end, |s| s.window.travel_mm[1] * NM_PER_MM)
    }
}

impl MeasurementBudget<'_> {
    /// 按完整查询的标准上限执行首查。投影未证时独立尝试定位两个不同合法根。
    /// 多根复核使用剩余工况额度，不影响首次轮迹与扫过的计数和原因。
    #[must_use]
    pub fn initial_geometry<'n>(
        &mut self,
        network: &'n crate::SharedNetworkRevision,
        query: &TrackQuery<'_>,
        steering: SteeringLimits,
        body: BodyEnvelope,
    ) -> (GeometryReport<'n>, ProjectionAudit) {
        if self.0.scope.is_some() {
            return (
                self.geometry(network, query, steering, body),
                ProjectionAudit::default(),
            );
        }
        let mut scope = Scope {
            window: GeometryWindow {
                travel_mm: [0, query.trace.length_mm()],
                projection_mm: query.station_window_mm,
            },
            audit: ProjectionAudit::default(),
            suspect: None,
        };
        let mut initial = MeasurementBudget(Work {
            stop: self.0.stop,
            scope: Some(&mut scope),
            ..Work::new(self.0.limit - self.0.used)
        });
        let geometry = initial.geometry(network, query, steering, body);
        self.0.used += initial.used();
        let mut audit = ProjectionAudit::default();
        if let Some(p) = scope.suspect
            && (matches!(
                geometry.tracks.outcome,
                TrackOutcome::Unproven {
                    reason: Failure::Projection,
                    ..
                }
            ) || matches!(
                geometry.sweep.outcome,
                SweepOutcome::Unproven {
                    reason: Failure::Projection,
                    ..
                }
            ))
        {
            let before = self.used();
            if let Ok(candidate) = Candidate::bind(network, query, &mut self.0)
                && let Ok(conflict) = candidate.surface.distinct_roots(p, &mut self.0)
            {
                audit.conflict = conflict;
            }
            audit.outside_work = self.used() - before;
        }
        (geometry, audit)
    }

    /// 在同一总额和取消信号下核对原始轨迹的一段。轮迹和扫过仍各受一次查询的专项上限约束。
    /// 调用结束后恢复整程范围，始终扣除实际用量。不能将各窗的结果当作运行时准入许可。
    ///
    /// # Errors
    /// 拒绝嵌套、逆序或越界窗口。建立窗口时停止则不执行回调。
    pub fn in_window<T>(
        &mut self,
        query: &TrackQuery<'_>,
        window: GeometryWindow,
        run: impl FnOnce(&mut MeasurementBudget<'_>) -> T,
    ) -> Result<(T, ProjectionAudit), Failure> {
        self.charge()?;
        if self.0.scope.is_some() {
            return Err(Failure::InvalidInput);
        }
        let mut scope = Scope {
            window,
            audit: ProjectionAudit::default(),
            suspect: None,
        };
        scope.validate(query)?;
        let mut scoped = MeasurementBudget(Work {
            stop: self.0.stop,
            scope: Some(&mut scope),
            ..Work::new(self.0.limit - self.0.used)
        });
        let value = run(&mut scoped);
        self.0.used += scoped.used();
        self.0.exhausted |= scoped.0.exhausted;
        Ok((value, scope.audit))
    }
}
