//! 从后轴转向区间与完整尺寸范围推导车头会到达的边，逐处核对已发布的道路限速。

use super::{Continuation, Error, Geometry, LaneEdgeOrdinal as Edge, Path, Replay};
use sha2::Digest;

impl Replay<'_> {
    pub(super) fn speed_limits(
        &mut self,
        path: Path,
        edges: &[Edge],
        verified: u32,
        geometry: &Geometry,
    ) -> Result<(), Error> {
        let [entry, .., exit] = edges else {
            return Err(Error::Path(path));
        };
        let missing = Error::Geometry(path);
        if geometry.progress_ratio_ppm.len() != edges.len()
            || i128::from(geometry.steering_from_mm) > i128::from(geometry.unwind_at_mm)
        {
            return Err(missing);
        }
        self.hash.update(geometry.steering_from_mm.to_le_bytes());
        self.hash.update(geometry.unwind_at_mm.to_le_bytes());
        self.hash.update((edges.len() as u64).to_le_bytes());
        let traffic = self.root.traffic();
        let minimums = traffic.vehicle_minimums();
        let design = traffic.path_design(path).ok_or(Error::Path(path))?;
        let lower = i128::from(geometry.steering_from_mm) + i128::from(minimums.front_mm);
        let upper = geometry
            .unwind_at_mm
            .checked_add(u64::from(design.front_mm))
            .ok_or(missing)?;
        self.charge(edges.len())?;
        let mut station = 0_u64;
        for (index, (&edge, &ratio)) in edges.iter().zip(&geometry.progress_ratio_ppm).enumerate() {
            if index + 1 == edges.len() {
                let limit = station
                    .checked_add(u64::from(minimums.rear_mm))
                    .ok_or(missing)?;
                if geometry.unwind_at_mm > limit {
                    return Err(Error::Unwind(path, geometry.unwind_at_mm, limit));
                }
            }
            let length = *traffic
                .lane_lengths_millimetres()
                .get(edge.index())
                .ok_or(missing)?;
            let end = station.checked_add(u64::from(length)).ok_or(missing)?;
            // 闭区间碰到接缝时兼查两边，不允许工具声明某条边可跳过。
            let affected = lower <= i128::from(end) && station <= upper;
            self.speed(path, edge, ratio, affected.then_some(verified))?;
            station = end;
        }
        let span = i128::from(upper) - lower;
        self.continuations(
            path,
            *entry,
            verified,
            u64::try_from(-lower).ok().map(|distance| (distance, span)),
            &geometry.upstream,
            true,
        )?;
        self.continuations(
            path,
            *exit,
            verified,
            upper.checked_sub(station).map(|distance| (distance, span)),
            &geometry.downstream,
            false,
        )
    }

    fn speed(
        &mut self,
        path: Path,
        edge: Edge,
        ratio: u32,
        verified: Option<u32>,
    ) -> Result<(), Error> {
        let missing = Error::Geometry(path);
        let pose = self
            .root
            .spatial()
            .and_then(|s| s.lane_pose())
            .ok_or(missing)?;
        let traffic = self.root.traffic();
        let speed = *traffic
            .lane_speed_limits_millimetres_per_second()
            .get(edge.index())
            .ok_or(missing)?;
        let length = *traffic
            .lane_lengths_millimetres()
            .get(edge.index())
            .ok_or(missing)?;
        if pose.lane_geometry(edge).is_none() || ratio == 0 || length == 0 {
            return Err(missing);
        }
        if let Some(limit) = verified {
            // 遇到限速下降时拍末已达标，拍初仍可更快。车头在本拍驶离受限
            // 区间时则要覆盖加速。静态重放的余量为零，世界绑定另按车型和步长核对。
            let peak = speed
                .saturating_add(self.speed_margin_mm_s)
                .min(laneflow_static_contract::MAX_SPEED_MM_S);
            let bound = (u64::from(ratio) * u64::from(peak)).div_ceil(1_000_000);
            if bound > u64::from(limit) {
                return Err(Error::Speed(path, edge, bound, limit));
            }
        }
        self.hash.update(edge.raw().to_le_bytes());
        self.hash.update(length.to_le_bytes());
        self.hash.update(ratio.to_le_bytes());
        self.hash.update(speed.to_le_bytes());
        Ok(())
    }

    // 证明记录按广度优先、路网邻接顺序排列，已经核对的前缀即为队列。
    // 每个分支按本次到达的剩余距离独立展开，不按边去重，也不分配搜索树。
    fn continuations(
        &mut self,
        path: Path,
        start: Edge,
        verified: u32,
        extent: Option<(u64, i128)>,
        records: &[Continuation],
        upstream: bool,
    ) -> Result<(), Error> {
        self.hash.update((records.len() as u64).to_le_bytes());
        let missing = Error::Geometry(path);
        let Some((required, span)) = extent else {
            return if records.is_empty() {
                Ok(())
            } else {
                Err(missing)
            };
        };
        let traffic = self.root.traffic();
        self.charge(records.len())?;
        let mut next = 0;
        for cursor in 0..=records.len() {
            if cursor > next {
                return Err(missing);
            }
            let (from, remaining) = if cursor == 0 {
                (start, required)
            } else {
                let previous = &records[cursor - 1];
                let length = *traffic
                    .lane_lengths_millimetres()
                    .get(previous.edge.index())
                    .ok_or(missing)?;
                let Some(rest) = previous.remaining_mm.checked_sub(u64::from(length)) else {
                    continue;
                };
                (previous.edge, rest)
            };
            let edges = if upstream {
                traffic.predecessors(from)
            } else {
                traffic.successors(from)
            }
            .ok_or(missing)?;
            self.charge(edges.len())?;
            if edges.is_empty() && remaining > 0 {
                return Err(missing);
            }
            for &edge in edges {
                let record = records.get(next).ok_or(missing)?;
                if record.edge != edge || record.remaining_mm != remaining {
                    return Err(missing);
                }
                self.hash.update(remaining.to_le_bytes());
                // 短出口之后可能还要走几条边才到最早受限站位。仍核对沿途的对应与长度。
                let length = *traffic
                    .lane_lengths_millimetres()
                    .get(edge.index())
                    .ok_or(missing)?;
                let affected = i128::from(remaining) - i128::from(length) <= span;
                self.speed(
                    path,
                    edge,
                    record.progress_ratio_ppm,
                    affected.then_some(verified),
                )?;
                next += 1;
            }
        }
        Ok(())
    }
}
