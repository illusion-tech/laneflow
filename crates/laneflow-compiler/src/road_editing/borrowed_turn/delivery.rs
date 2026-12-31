//! 仅从本轮已完成最终制品读回和连续几何验证的 Trial 导出。
//! 完整生成输入留在编制侧。独立结果没有快照、授权或时间保证。
use super::{PassageOrigin, Trial};
use laneflow_format::borrowed_geometry::{
    EDGE_BYTES, Error, Identity, MAX_BYTES, PREFIX, RULE, View,
};

impl Trial {
    /// 产生与精确 LFCA 配套的独立几何结果。宿主在发布时另存两份制品的长度与摘要。
    ///
    /// # Errors
    /// 记录超出调用方字节上限、内存不足或无法按当前规则读回时无结果。
    pub fn geometry_record(&self, byte_limit: usize) -> Result<Vec<u8>, Error> {
        // 先计量再一次预留，拒绝路径不会先构建超限的完整副本。
        let limit = byte_limit.min(MAX_BYTES);
        let mut size = PREFIX.len() + 4 + 8 + 32 + 1;
        for path in self.paths() {
            let edges = path.route_edges().len();
            let bytes = edges.checked_mul(EDGE_BYTES).ok_or(Error::Budget)?;
            size = size
                .checked_add(bytes)
                .and_then(|s| s.checked_add(37 + usize::from(path.steering.is_some()) * 20))
                .filter(|&s| s <= limit)
                .ok_or(Error::Budget)?;
        }
        for pair in self.pairs() {
            size += 43
                + usize::from(pair.separation_um.is_some()) * 8
                + usize::from(pair.contacts.is_some()) * 32;
            if size > limit {
                return Err(Error::Budget);
            }
        }
        let mut out = Vec::new();
        out.try_reserve_exact(size).map_err(|_| Error::Budget)?;
        let artifact = self.output.canonical_artifact();
        out.extend_from_slice(PREFIX);
        out.extend_from_slice(&RULE.to_le_bytes());
        out.extend_from_slice(&artifact.byte_length().get().to_le_bytes());
        out.extend_from_slice(artifact.digest().as_bytes());
        out.push(u8::try_from(self.paths().len()).map_err(|_| Error::Path)?);
        for path in self.paths() {
            for mm in [path.start_mm, path.unwind_mm, path.exit_mm] {
                out.extend_from_slice(&mm.to_le_bytes());
            }
            out.push(u8::from(path.steering.is_some()));
            if let Some(turn) = path.steering {
                out.extend_from_slice(&turn.minimum_rear_radius_m.to_le_bytes());
                out.extend_from_slice(&turn.maximum_curvature_rate_per_m2.to_le_bytes());
                out.extend_from_slice(&turn.verified_speed_mm_s.to_le_bytes());
            }
            let edges = path.route_edges();
            if edges.len() != path.ratio_ppm.len() || edges.len() + 1 != path.stations_mm.len() {
                return Err(Error::Path);
            }
            out.extend_from_slice(
                &u32::try_from(edges.len())
                    .map_err(|_| Error::Path)?
                    .to_le_bytes(),
            );
            for (i, edge) in edges.iter().enumerate() {
                out.extend_from_slice(edge.into_untyped().as_bytes());
                out.extend_from_slice(&path.stations_mm[i].to_le_bytes());
                out.extend_from_slice(&path.ratio_ppm[i].to_le_bytes());
            }
            out.extend_from_slice(&path.stations_mm[edges.len()].to_le_bytes());
        }
        for pair in self.pairs() {
            for index in pair.pair {
                out.push(u8::try_from(index).map_err(|_| Error::Pair)?);
            }
            for side in pair.coverage {
                if side.origin != PassageOrigin::Tool {
                    return Err(Error::Pair);
                }
                for mm in [
                    side.width_mm,
                    side.front_mm[0],
                    side.front_mm[1],
                    side.rear_mm[0],
                    side.rear_mm[1],
                ] {
                    out.extend_from_slice(&mm.to_le_bytes());
                }
            }
            out.push(
                u8::from(pair.following)
                    | (u8::from(pair.separation_um.is_some()) << 1)
                    | (u8::from(pair.contacts.is_some()) << 2),
            );
            if let Some(um) = pair.separation_um {
                out.extend_from_slice(&um.to_le_bytes());
            }
            if let Some(bounds) = pair.contacts {
                for mm in bounds.into_iter().flatten() {
                    out.extend_from_slice(&mm.to_le_bytes());
                }
            }
        }
        if out.len() != size {
            return Err(Error::Length);
        }
        View::check(&out, Identity::of(&out), limit)?;
        Ok(out)
    }
}
