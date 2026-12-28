//! 编制示例路网用的中心线：给出拐点，拐角处换成圆弧。
// 各示例用其中一部分。
#![allow(dead_code)]

use bevy_math::Vec2;
use laneflow_compiler::CanonicalPoint3F32Input;

/// 圆弧上相邻两点的方向最多相差这么多（弧度）。
const FINEST: f32 = 0.05;

/// 依次经过 `corners` 的折线，拐角换成半径 `radius` 的圆弧；边太短时圆弧相应变小。
pub(super) fn rounded(corners: &[Vec2], radius: f32) -> Vec<Vec2> {
    let mut line = vec![corners[0]];
    for three in corners.windows(3) {
        let [before, corner, after] = [three[0], three[1], three[2]];
        let (into, out) = ((corner - before).normalize(), (after - corner).normalize());
        let turn = into.angle_to(out);
        let half = libm::tanf(turn.abs() * 0.5);
        let room = before.distance(corner).min(corner.distance(after));
        let reach = (radius * half).min(room);
        if half < 1.0e-3 {
            continue;
        }
        let radius = reach / half;
        let centre = corner - into * reach + into.perp() * radius * turn.signum();
        let from = corner - into * reach - centre;
        let steps = (turn.abs() / FINEST).ceil().max(1.0) as usize;
        line.extend((0..=steps).map(|step| {
            let angle = turn * step as f32 / steps as f32;
            centre + Vec2::from_angle(angle).rotate(from)
        }));
    }
    let end = corners[corners.len() - 1];
    line.push(end);
    line.dedup_by(|next, kept| next.distance(*kept) < 0.01);
    if let Some(last) = line.last_mut() {
        *last = end;
    }
    line
}

pub(super) fn length(line: &[Vec2]) -> f32 {
    line.windows(2).map(|pair| pair[0].distance(pair[1])).sum()
}

/// 移动终点，让最后一段直路把全长补到 `total`。
pub(super) fn stretch(mut line: Vec<Vec2>, total: f32) -> Vec<Vec2> {
    let short = total - length(&line);
    let last = line.len() - 1;
    let ahead = (line[last] - line[last - 1]).normalize();
    line[last] += ahead * short;
    line
}

/// 向右平移 `distance`；`y` 朝南，行进方向的右侧是顺时针一侧。
pub(super) fn aside(line: &[Vec2], distance: f32) -> Vec<Vec2> {
    (0..line.len())
        .map(|index| {
            let before = line[index.saturating_sub(1)];
            let after = line[(index + 1).min(line.len() - 1)];
            line[index] + (after - before).normalize().perp() * distance
        })
        .collect()
}

pub(super) fn points(line: &[Vec2]) -> Vec<CanonicalPoint3F32Input> {
    line.iter()
        .map(|point| CanonicalPoint3F32Input {
            x: point.x,
            y: 0.0,
            z: point.y,
        })
        .collect()
}
