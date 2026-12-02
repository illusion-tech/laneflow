//! 按走廊递增站位生成宿主绘制所用的道路截面。坐标在绑定的规范框架内，以米计。
use laneflow_static_contract::{
    AuthoringLaneOrdinal, CanonicalFrameOrdinal, FacilityBandOrdinal, NetworkRevisionId,
    RoadCorridorOrdinal,
};
use laneflow_static_network::{
    BoundaryExtent, BoundaryOwner, CorridorElement, SharedNetworkRevision,
};

/// 已发布走廊内的一条可显示路幅或设施带。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoadStrip {
    /// 编制车道，跨越它的所有独立图边。
    Lane(AuthoringLaneOrdinal),
    /// 有自身横向边界的设施带。
    Facility(FacilityBandOrdinal),
}

/// 绑定指定修订、规范框架和走廊的静态表现视图。
pub struct LaneFlowRoadSurface<'a> {
    root: &'a SharedNetworkRevision,
    corridor: RoadCorridorOrdinal,
    frame: CanonicalFrameOrdinal,
    length_mm: u64,
}

/// 一个截面上的参考线位置与水平前向。左向为竖直上向叉乘前向。
#[derive(Clone, Copy, Debug)]
pub struct RoadSurfacePoint {
    /// 参考线上的三维位置，单位米。
    pub center_m: [f64; 3],
    /// 递增站位的单位水平切向（x、z）。
    pub forward_xz: [f64; 2],
}

impl RoadSurfacePoint {
    /// 从参考线按有符号左偏移和竖直高度得到规范框架中的世界点，输入与输出均为米。
    #[must_use]
    pub fn offset(self, left_m: f64, height_m: f64) -> [f64; 3] {
        let [x, y, z] = self.center_m;
        let [hx, hz] = self.forward_xz;
        [x + hz * left_m, y + height_m, z - hx * left_m]
    }
}

impl<'a> LaneFlowRoadSurface<'a> {
    /// 未提供完整路面、框架不符或修订不符时拒绝绑定。
    #[must_use]
    pub fn bind(
        root: &'a SharedNetworkRevision,
        revision: NetworkRevisionId,
        frame: CanonicalFrameOrdinal,
        corridor: RoadCorridorOrdinal,
    ) -> Option<Self> {
        let map = root.station_mapping();
        let length_mm = map.corridor_domain(corridor)?.length_mm();
        let spans = map.surface_spans(corridor);
        if revision != root.network_revision()
            || length_mm == 0
            || spans.is_empty()
            || spans.iter().any(|span| span.frame != frame)
        {
            return None;
        }
        Some(Self {
            root,
            corridor,
            frame,
            length_mm,
        })
    }

    /// 当前走廊的规范路面分段；绘制曲面时包含这些端点。
    pub fn spans(&self) -> &[laneflow_static_network::RoadSurfaceSpan] {
        self.root.station_mapping().surface_spans(self.corridor)
    }

    /// 依走廊的横向结构顺序枚举所有带。
    pub fn strips(&self) -> impl Iterator<Item = RoadStrip> + '_ {
        let rel = self.root.traffic().relations();
        rel.corridor_elements(self.corridor)
            .into_iter()
            .flatten()
            .flat_map(move |element| {
                let (lanes, band) = match *element {
                    CorridorElement::RoadSection(s) => {
                        (rel.section_lanes(s).unwrap_or_default(), None)
                    }
                    CorridorElement::FacilityBand(b) => (&[][..], Some(b)),
                };
                lanes
                    .iter()
                    .copied()
                    .map(RoadStrip::Lane)
                    .chain(band.map(RoadStrip::Facility))
            })
    }

    /// 当前走廊发布的有限命名区间。
    pub fn boundaries(&self) -> impl Iterator<Item = &'a BoundaryExtent> + '_ {
        self.root
            .station_mapping()
            .boundary_extents()
            .iter()
            .filter(|e| e.corridor == self.corridor)
    }

    /// 在走廊局部毫米站位采样规范路面。
    #[must_use]
    pub fn sample(&self, station_mm: u64) -> Option<RoadSurfacePoint> {
        let (center_m, forward_xz) =
            self.root
                .station_mapping()
                .surface_frame_at(self.corridor, self.frame, station_mm)?;
        Some(RoadSurfacePoint {
            center_m,
            forward_xz,
        })
    }

    /// 指定截面上该带的左右边界左偏移，单位米。两类带共用端点间的线性插值。
    #[must_use]
    pub fn offsets_m(&self, strip: RoadStrip, station_mm: u64) -> Option<[f64; 2]> {
        if station_mm > self.length_mm {
            return None;
        }
        let map = self.root.station_mapping();
        let rel = self.root.traffic().relations();
        let [a, b] = match strip {
            RoadStrip::Lane(lane) => {
                if rel.section_corridor(rel.authoring_section(lane)?)? != self.corridor {
                    return None;
                }
                map.lane_footprint(lane)?
                    .ends_mm
                    .map(|end| end.map(f64::from))
            }
            RoadStrip::Facility(band) => {
                let end = |s| {
                    let bounds = map.facility_band_bounds(self.corridor, band, [s; 2])?;
                    Some(
                        [bounds.left_mm, bounds.right_mm]
                            .map(|[lo, hi]| (lo as f64).midpoint(hi as f64)),
                    )
                };
                [end(0)?, end(self.length_mm)?]
            }
        };
        let t = station_mm as f64 / self.length_mm as f64;
        Some(std::array::from_fn(|i| (a[i] + (b[i] - a[i]) * t) / 1000.))
    }

    /// 命名边界所在接缝的左偏移，单位米。站位须在命名区间内。
    #[must_use]
    pub fn boundary_offset_m(&self, extent: &BoundaryExtent, station_mm: u64) -> Option<f64> {
        if extent.corridor != self.corridor
            || !(extent.stations_mm[0]..=extent.stations_mm[1]).contains(&station_mm)
        {
            return None;
        }
        let extents = self.root.station_mapping().boundary_extents();
        // 按地址定位候选元素，再核对引用归属，无须按边界内容排序或扫描。
        let offset = std::ptr::from_ref(extent)
            .addr()
            .checked_sub(extents.as_ptr().addr())?;
        let candidate = extents.get(offset / size_of::<BoundaryExtent>())?;
        if !std::ptr::eq(candidate, extent) {
            return None;
        }
        if let Some((gap, _)) = self.root.lane_gap(extent.owner, extent.left_index).ok()? {
            let [left, right] = gap.lanes.map(RoadStrip::Lane);
            return Some(
                self.offsets_m(left, station_mm)?[1]
                    .midpoint(self.offsets_m(right, station_mm)?[0]),
            );
        }
        let rel = self.root.traffic().relations();
        let i = extent.left_index as usize;
        let strip = match extent.owner {
            BoundaryOwner::Section(section) => {
                RoadStrip::Lane(*rel.section_lanes(section)?.get(i)?)
            }
            BoundaryOwner::Corridor(owner) => match *rel.corridor_elements(owner)?.get(i)? {
                CorridorElement::RoadSection(section) => {
                    RoadStrip::Lane(*rel.section_lanes(section)?.last()?)
                }
                CorridorElement::FacilityBand(b) => RoadStrip::Facility(b),
            },
        };
        Some(self.offsets_m(strip, station_mm)?[1])
    }
}
