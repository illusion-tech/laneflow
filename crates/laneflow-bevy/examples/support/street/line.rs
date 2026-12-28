//! 折线的取样与平移。横向以行进方向的右侧为正。
use bevy_math::Vec3;

/// 行进方向的右侧单位向量，位于水平面内。
pub(crate) fn right_of(ahead: Vec3) -> Vec3 {
    Vec3::new(-ahead.z, 0.0, ahead.x).normalize_or_zero()
}

/// 折线在第 `index` 点处的行进方向。
pub(crate) fn heading(line: &[Vec3], index: usize) -> Vec3 {
    let before = line[index.saturating_sub(1)];
    let after = line[(index + 1).min(line.len() - 1)];
    let ahead = Vec3::new(after.x - before.x, 0.0, after.z - before.z);
    ahead.normalize_or(Vec3::X)
}

pub(crate) fn length(line: &[Vec3]) -> f32 {
    line.windows(2).map(|pair| pair[0].distance(pair[1])).sum()
}

/// 去掉重合的点；相邻两点至少相距 1 厘米。
pub(crate) fn tidy(mut line: Vec<Vec3>) -> Vec<Vec3> {
    line.dedup_by(|next, kept| next.distance(*kept) < 0.01);
    line
}

/// 去掉离前后太近的点，首尾保留。两点只差几厘米时，方向稍有偏差，两侧的边线就会交叉。
pub(crate) fn spaced(line: &[Vec3]) -> Vec<Vec3> {
    const CLOSEST: f32 = 0.2;
    let last = line[line.len() - 1];
    let mut kept = vec![line[0]];
    for &point in &line[1..line.len() - 1] {
        let before = kept[kept.len() - 1];
        if [before, last]
            .iter()
            .all(|near| near.distance(point) >= CLOSEST)
        {
            kept.push(point);
        }
    }
    kept.push(last);
    kept
}

/// 每段不超过 `step`，保留原有的点。
pub(crate) fn resample(line: &[Vec3], step: f32) -> Vec<Vec3> {
    let mut points = vec![line[0]];
    for pair in line.windows(2) {
        let count = (pair[0].distance(pair[1]) / step).ceil().max(1.0) as usize;
        points.extend((1..=count).map(|part| pair[0].lerp(pair[1], part as f32 / count as f32)));
    }
    points
}

/// 向右平移 `distance`。
pub(crate) fn offset(line: &[Vec3], distance: f32) -> Vec<Vec3> {
    (0..line.len())
        .map(|index| line[index] + right_of(heading(line, index)) * distance)
        .collect()
}

/// 里程 `along` 处的位置与行进方向。
pub(crate) fn at(line: &[Vec3], along: f32) -> (Vec3, Vec3) {
    let mut left = along.max(0.0);
    let last = line.len() - 2;
    for (index, pair) in line.windows(2).enumerate() {
        let step = pair[0].distance(pair[1]);
        if left <= step || index == last {
            let share = (left / step.max(f32::EPSILON)).min(1.0);
            return (pair[0].lerp(pair[1], share), heading(pair, 0));
        }
        left -= step;
    }
    (line[0], Vec3::X)
}

/// 折线上离 `point` 最近处的里程，与到那里的距离。
pub(crate) fn nearest(line: &[Vec3], point: Vec3) -> (f32, f32) {
    let mut travelled = 0.0;
    let mut best = (0.0, f32::MAX);
    for pair in line.windows(2) {
        let (way, step) = (pair[1] - pair[0], pair[0].distance(pair[1]));
        let share = ((point - pair[0]).dot(way) / way.length_squared()).clamp(0.0, 1.0);
        let away = point.distance(pair[0].lerp(pair[1], share));
        if away < best.1 {
            best = (travelled + step * share, away);
        }
        travelled += step;
    }
    best
}

/// 从里程 `from` 到 `to` 的一段；范围为空时返回空列表。
pub(crate) fn slice(line: &[Vec3], from: f32, to: f32) -> Vec<Vec3> {
    let mut part = Vec::new();
    let mut travelled = 0.0;
    for pair in line.windows(2) {
        let step = pair[0].distance(pair[1]);
        let (start, end) = (from.max(travelled), to.min(travelled + step));
        if step > 0.0 && start < end {
            if part.is_empty() {
                part.push(pair[0].lerp(pair[1], (start - travelled) / step));
            }
            part.push(pair[0].lerp(pair[1], (end - travelled) / step));
        }
        travelled += step;
    }
    part
}

/// 按「画多长、空多长」切成虚线。
pub(crate) fn dashes(line: &[Vec3], drawn: f32, gap: f32) -> Vec<Vec<Vec3>> {
    let total = length(line);
    let count = (total / (drawn + gap)).ceil() as usize;
    (0..count)
        .map(|index| {
            let from = index as f32 * (drawn + gap);
            slice(line, from, (from + drawn).min(total))
        })
        .filter(|dash| dash.len() > 1)
        .collect()
}
