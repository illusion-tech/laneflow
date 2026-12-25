//! 官网首页演示：在浏览器里推进受保护转向走廊。设计见 `docs/design/website.md` 第 5 节。
//!
//! 本 crate 拥有场景、步长、车辆补充、路权选择、位姿提取与摘要；页面拥有时钟、镜头、
//! 绘制与控件。它是仓库内部工具，不是 LaneFlow 的公开 API，也不表示浏览器是受支持的平台。

mod corridor;
#[cfg(target_arch = "wasm32")]
mod web;

pub use corridor::{
    CorridorDemo, DemoError, Frame, LANE_WIDTH_M, STATE_STRIDE, STOP_LINE_STRIDE, Scene, TICK_MS,
};
#[cfg(target_arch = "wasm32")]
pub use web::WebCorridorDemo;

/// 核对用的固定负载：车辆数。
pub const VERIFY_VEHICLES: usize = 100;
/// 核对用的固定负载：每个种子推进的拍数。
pub const VERIFY_TICKS: u32 = 6_000;
/// 核对用的固定负载：种子。
pub const VERIFY_SEEDS: [u32; 5] = [0, 1, 2, 3, 4];
