//! 在原投影域内复用参考姿态，按车体局部坐标求竖直高差。
//! 不接收外部姿态或路面样本，也不决定某项车型约束是否满足。
use std::sync::atomic::{AtomicBool, Ordering};

use super::interval::Interval as I;
use super::pose::{PoseRate, Vector};
use super::{
    BodyEnvelope, Candidate, Failure, GeometryReport, Piece, Pose, PoseBounds, SWEEP_WORK_LIMIT,
    SteeringLimits, TRACK_WORK_LIMIT, TrackQuery, Work,
};
use crate::SharedNetworkRevision;

/// 同一批只读测量共用的单向取消信号。取消后必须整体丢弃测量结果。
#[derive(Debug, Default)]
pub struct Cancellation(AtomicBool);

impl Cancellation {
    /// 请求停止本批次，包括正在执行的子查询。
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    /// 本批次是否已取消。
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// 一次连续测量的公共计数器。几何专项额度和外部求界工作共用总额。
pub struct MeasurementBudget<'a>(Work<'a>);

impl<'a> MeasurementBudget<'a> {
    /// 从零开始计量，子查询继承同一取消信号。
    #[must_use]
    pub fn new(limit: u32, stop: &'a Cancellation) -> Self {
        Self(Work {
            stop: Some(stop),
            ..Work::new(limit)
        })
    }

    /// 已扣的逻辑工作数，包含失败尝试。
    #[must_use]
    pub fn used(&self) -> u32 {
        self.0.used
    }

    /// 在执行一个额外的定长操作之前扣一项。
    ///
    /// # Errors
    /// 总额已用完或批次取消时返回工作停止信号。交付前须单独检查批次取消标记。
    pub fn charge(&mut self) -> Result<(), Failure> {
        self.0.charge()
    }

    fn child(&self, cap: u32) -> Work<'a> {
        Work {
            stop: self.0.stop,
            ..Work::new(cap.min(self.0.limit - self.0.used))
        }
    }

    /// 依次核对轮迹和扫过。每项保留生产上限，后一项只能使用前一项扣除后的余额。
    #[must_use]
    pub fn geometry<'n>(
        &mut self,
        network: &'n SharedNetworkRevision,
        query: &TrackQuery<'_>,
        steering: SteeringLimits,
        body: BodyEnvelope,
    ) -> GeometryReport<'n> {
        let tracks = network.measure_tracks::<false>(query, steering, self.child(TRACK_WORK_LIMIT));
        self.0.used += tracks.work;
        let sweep = network.sweep_report(query, body, self.child(SWEEP_WORK_LIMIT));
        self.0.used += sweep.work;
        GeometryReport { tracks, sweep }
    }

    /// 按原行程起点量起的闭区间（纳米）求参考姿态，保留原轨迹参数和完整求根范围。
    /// 这里只核对姿态和求高，车道资格、路幅、转向及实体另由整车查询核对。
    ///
    /// # Errors
    /// 无法绑定、姿态未证或工作停止时返回几何原因。光滑接缝给出精确分段位置。
    pub fn section<'n>(
        &mut self,
        network: &'n SharedNetworkRevision,
        query: &'n TrackQuery<'n>,
        range_nm: [u64; 2],
    ) -> Result<ReferenceSection<'n>, SectionError> {
        let work = &mut self.0;
        work.charge()?;
        let candidate = Candidate::bind(network, query, work)?;
        let [lo, hi] = range_nm;
        if lo > hi || hi > candidate.trace_length_nm {
            return Err(Failure::InvalidInput.into());
        }
        let motion = match candidate.trace.piece(&candidate.surface, range_nm, work)? {
            Piece::Motion(m) => m,
            Piece::Join {
                at, smooth: true, ..
            } if lo < at && at < hi => {
                return Err(SectionError::SplitAt(at));
            }
            Piece::Join { .. } => return Err(Failure::SteeringSeam.into()),
        };
        work.charge()?;
        let pose = candidate.pose(&motion, work)?;
        let centre = if lo == hi {
            None
        } else {
            let mid = lo + (hi - lo) / 2;
            let (h, dh) = motion.heading()?;
            work.charge()?;
            let rate = pose.rates(query.axles, motion.v, h, dh)?;
            let Piece::Motion(m) = candidate.trace.piece(&candidate.surface, [mid; 2], work)?
            else {
                return Err(Failure::SteeringSeam.into());
            };
            work.charge()?;
            let centre = candidate.pose(&m, work)?;
            let offset = (-I::meters(mid - lo)).hull(I::meters(hi - mid));
            Some((centre, rate, offset))
        };
        Ok(ReferenceSection {
            candidate,
            pose,
            centre,
        })
    }
}

/// 无法用同一组导数覆盖所查行程的原因。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectionError {
    /// 在指定行程参数（纳米）处分成两个共端闭区间。
    SplitAt(u64),
    /// 绑定、求界或工作量错误。
    Geometry(Failure),
}

impl From<Failure> for SectionError {
    fn from(value: Failure) -> Self {
        Self::Geometry(value)
    }
}

/// 同一受检修订、同层路面和一段原始行程上的姿态证据。
pub struct ReferenceSection<'a> {
    candidate: Candidate<'a, 'a>,
    pose: Pose,
    centre: Option<(Pose, PoseRate, I)>,
}

/// 局部闭盒内所有点在整段行程上的有符号竖直高差。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfaceGap {
    /// 点的高度减去其实际水平位置处的路面高度，单位米。
    pub vertical_m: [f64; 2],
    /// 行程中点（向下取整到纳米）和局部纵横中点处的高差，保留全部高度误差。
    /// 可作为最小值的上界，不能代替整段下界。
    pub centre_m: [f64; 2],
    /// 行程、纵向、横向对中心式余项的各自绝对贡献上界，单位米。可用于选择细分方向。
    pub variation_m: [f64; 3],
}

impl ReferenceSection<'_> {
    /// 所查行程的完整姿态包络。
    #[must_use]
    pub fn pose(&self) -> PoseBounds {
        self.pose.bounds()
    }

    /// 将整车包络变换到规范坐标框架，返回三个坐标的闭区间，单位米。
    ///
    /// # Errors
    /// 车型尺寸无效或变换结果非有限时拒绝给出范围。
    pub fn body_bounds(&self, body: BodyEnvelope) -> Result<[[f64; 2]; 3], Failure> {
        if !body.valid(self.candidate.query.axles.wheelbase_m) {
            return Err(Failure::InvalidInput);
        }
        let [a, b, c] = body.ranges();
        let position = self.pose.point(a, b, c);
        if !position.into_iter().all(I::finite) {
            return Err(Failure::Pose);
        }
        Ok(position.map(I::bounds))
    }

    /// 对后轴坐标系中沿前、左、上三个方向的闭区间求高差。包含两个端点和全部内部点。
    ///
    /// # Errors
    /// 拒绝非有限或倒置的局部区间。投影、误差或计数不足时不返回高差。
    pub fn surface_gap(
        &self,
        local_m: [[f64; 2]; 3],
        budget: &mut MeasurementBudget<'_>,
    ) -> Result<SurfaceGap, Failure> {
        let work = &mut budget.0;
        work.charge()?;
        let [a, b, c] = local_m.map(|[lo, hi]| I { lo, hi });
        if ![a, b, c].into_iter().all(I::finite) {
            return Err(Failure::InvalidInput);
        }
        let [x, y, z] = self.pose.point(a, b, c);
        let road = self.candidate.surface.project([x, z], work)?;
        let direct = y - road.height;

        // 同一刚体点随行程移动。先对高度差求导，再乘各方向偏移，
        // 避免把同一坡面上车身和路面的共同升高重复计入误差。
        let difference = |v: Vector| v[1] - road.gradient[0] * v[0] - road.gradient[1] * v[2];
        let (pose, ds) = match &self.centre {
            None => (&self.pose, I::ZERO),
            Some((centre, rate, offset)) => {
                let v = std::array::from_fn(|i| {
                    rate.rear[i] + a * rate.forward[i] + b * rate.left[i] + c * rate.up[i]
                });
                (centre, difference(v) * *offset)
            }
        };
        let centre = |i: I| I::point(i.lo.midpoint(i.hi));
        let da = difference(self.pose.forward) * (a - centre(a));
        let db = difference(self.pose.left) * (b - centre(b));
        // 高度区间含轮廓测量误差，中心点也必须保留整个高度区间。
        let [x, y, z] = pose.point(centre(a), centre(b), c);
        let mid = self.candidate.surface.project([x, z], work)?;
        let at_centre = y - mid.height;
        let gap = direct
            .intersect(at_centre + ds + da + db)
            .filter(|i| i.finite())
            .ok_or(Failure::Projection)?;
        Ok(SurfaceGap {
            vertical_m: gap.bounds(),
            centre_m: gap
                .intersect(at_centre)
                .ok_or(Failure::Projection)?
                .bounds(),
            variation_m: [ds, da, db].map(|v| v.abs().hi),
        })
    }
}
