//! 停车与换路示例共用的街区：四条单行车道首尾相接，绕街区逆时针一圈，拐角是圆弧。
//!
//! 每条车道从拐角开始，到下一个拐角之前为止；长度是整数，脚本按里程写起来方便，
//! 街区的大小由长度推出。
use bevy_math::Vec2;

use super::bends;

/// 拐角处车道中心线的半径（米）。
pub(super) const CORNER: f32 = 12.0;
const LONG: f32 = 120.0;
const SHORT: f32 = 60.0;

pub(super) struct Side {
    pub key: &'static str,
    pub line: Vec<Vec2>,
}

/// 街区东北角：四条车道中心线所在的矩形从原点向东、向北铺开。
pub(super) fn north_east() -> Vec2 {
    let quarter = [Vec2::ZERO, Vec2::X * CORNER, Vec2::splat(CORNER)];
    let arc = bends::length(&bends::rounded(&quarter, CORNER));
    Vec2::new(LONG, -SHORT) + Vec2::new(1.0, -1.0) * (2.0 * CORNER - arc)
}

pub(super) fn sides() -> [Side; 4] {
    let Vec2 { x: east, y: north } = north_east();
    let r = CORNER;
    [
        ("south", LONG, [(0.0, -r), (0.0, 0.0), (east - r, 0.0)]),
        (
            "east",
            SHORT,
            [(east - r, 0.0), (east, 0.0), (east, north + r)],
        ),
        (
            "north",
            LONG,
            [(east, north + r), (east, north), (r, north)],
        ),
        ("west", SHORT, [(r, north), (0.0, north), (0.0, -r)]),
    ]
    .map(|(key, length, corners)| {
        let line = bends::rounded(&corners.map(Vec2::from), r);
        debug_assert!((bends::length(&line) - length).abs() < 0.01);
        Side { key, line }
    })
}
