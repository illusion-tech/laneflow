use super::*;

#[derive(Clone)]
pub(super) struct Bend {
    path: Path,
    pub offset: Vec3,
    pub axis: Vec3,
    pub depth: f64,
    anchor: Vec3,
    outward: Vec3,
    pub scale: f64,
}

#[derive(Clone)]
pub(super) struct Shape {
    pub bends: Vec<Bend>,
    start: Path,
    end: Path,
    pub size: usize,
    pub parameters: Parameters,
}

fn endpoint(a: Vec3, b: Vec3, clamp: Option<Vec3>, params: Parameters, limits: Limits) -> Path {
    let mut points = vec![a];
    let Some(clamp) = clamp else {
        return points;
    };
    if matches!(params.ends, Ends::ProjectNear | Ends::Project) {
        return points;
    }
    let axis = normalized(sub(b, a));
    let delta = angle(axis, clamp).to_degrees();
    if params.ends == Ends::BothChords {
        // 短直边一端的横向修正会改变另一端弦。两端分别留出一弦，
        // 用中间弦闭合。朝原弦靠拢至多 0.85°，留出规范坐标的舍入余量。
        let turn = delta - delta.clamp(-0.85, 0.85);
        points.push(add(a, scale(rotated(axis, turn.to_radians()), 0.1025)));
        return points;
    }
    if delta.abs() <= 0.86 {
        return points;
    }
    let allowance = if params.ends == Ends::Gradual {
        0.72
    } else {
        0.1
    };
    let mut heading = delta.signum() * (delta.abs() - allowance).max(0.);
    let mut tip = a;
    for _ in 0..64 {
        tip = add(tip, scale(rotated(axis, heading.to_radians()), 0.1025));
        points.push(tip);
        if heading.abs() <= params.turn_step_degrees {
            break;
        }
        heading -= params.turn_step_degrees * heading.signum();
    }
    if params.ends == Ends::ReturnToSource {
        let lateral = dot(sub(tip, a), normal(axis));
        let back = -limits.direction_degrees() * 0.42 * lateral.signum();
        if back != 0. && (back - heading).abs() <= limits.direction_degrees() - 0.15 {
            let distance = (lateral / back.to_radians().sin()).abs();
            if distance > 0.101 && distance < 0.8 * length(sub(b, a)) {
                points.push(add(tip, scale(rotated(axis, back.to_radians()), distance)));
            }
        }
    }
    points
}

fn intervals(turn: f64, params: Parameters) -> usize {
    let count = (turn.abs() / params.turn_step_degrees.to_radians()).ceil() as usize;
    // 大折角多铺一弦，减小两侧接续所需的转角。
    count.max(1) + usize::from(params.centered_steps && count > 4)
}

pub(super) struct Layout {
    start: Path,
    end: Path,
    pub size: usize,
    pub hard_corners: usize,
}
impl Layout {
    pub fn new(
        source: &[Vec3],
        clamps: [Option<Vec3>; 2],
        params: Parameters,
        limits: Limits,
    ) -> Option<Self> {
        let n = source.len();
        let start = endpoint(source[0], source[1], clamps[0], params, limits);
        let end = endpoint(
            source[n - 1],
            source[n - 2],
            clamps[1].map(|d| scale(d, -1.)),
            params,
            limits,
        );
        let mut size = start.len() + end.len();
        let mut hard_corners = 0;
        for w in source.windows(3) {
            let incoming = normalized(sub(w[1], w[0]));
            let outgoing = normalized(sub(w[2], w[1]));
            let turn = angle(incoming, outgoing);
            hard_corners += usize::from(turn.abs() > SOFT_KINK_MAX_DEG.to_radians());
            let count = intervals(turn, params);
            if count > 175 || !turn.is_finite() || turn.abs() > 178_f64.to_radians() {
                return None;
            }
            size += count;
        }
        Some(Self {
            start,
            end,
            size,
            hard_corners,
        })
    }
}

impl Bend {
    fn new(before: Vec3, anchor: Vec3, after: Vec3, params: Parameters) -> Self {
        let u = normalized(sub(anchor, before));
        let v = normalized(sub(after, anchor));
        let turn = angle(u, v);
        let axis = normalized(add(u, v));
        let mut bend = Self {
            path: Vec::new(),
            offset: [0.; 3],
            axis,
            depth: 0.,
            anchor,
            outward: scale(normal(axis), turn.signum()),
            scale: 1.,
        };
        if turn.abs() <= params.turn_step_degrees.to_radians() {
            bend.path.push(anchor);
            return bend;
        }
        let count = intervals(turn, params);
        let directions = (1..count).map(|i| {
            let heading = if params.centered_steps {
                // 以角平分线为中心使用完整角步长，余下转角由首末接缝平分。
                let step = params.turn_step_degrees.to_radians().copysign(turn);
                turn * 0.5 + (i as f64 - count as f64 * 0.5) * step
            } else {
                turn * (i as f64 / count as f64)
            };
            rotated(u, heading)
        });
        let span = directions
            .clone()
            .fold([0.; 3], |p, d| add(p, scale(d, params.chord_m)));
        let cut = cross(span, v) / cross(u, v);
        let mut point = sub(anchor, scale(u, cut));
        bend.path = Vec::with_capacity(count);
        bend.path.push(point);
        for d in directions {
            point = add(point, scale(d, params.chord_m));
            bend.path.push(point);
        }
        bend.depth = bend
            .path
            .windows(2)
            .map(|w| {
                let chord = sub(w[1], w[0]);
                let t = (dot(sub(anchor, w[0]), chord) / dot(chord, chord)).clamp(0., 1.);
                length(sub(add(w[0], scale(chord, t)), anchor))
            })
            .fold(f64::INFINITY, f64::min);
        bend
    }
}

impl Shape {
    pub fn new(source: &[Vec3], layout: &Layout, params: Parameters) -> Self {
        let bends = source
            .windows(3)
            .map(|w| Bend::new(w[0], w[1], w[2], params))
            .collect();
        Self {
            bends,
            start: layout.start.clone(),
            end: layout.end.clone(),
            size: layout.size,
            parameters: params,
        }
    }

    pub fn place(&mut self, source: &[Vec3], clamps: [Option<Vec3>; 2], params: Parameters) {
        self.parameters = params;
        let bends = &mut self.bends;
        for bend in bends.iter_mut() {
            bend.offset = if bend.depth == 0. {
                [0.; 3]
            } else {
                scale(
                    bend.outward,
                    -params.initial_offset_depth_ratio * bend.depth,
                )
            };
        }
        if !bends.is_empty() && matches!(params.ends, Ends::Project | Ends::ProjectNear) {
            for (side, clamp) in clamps.into_iter().enumerate() {
                let Some(tangent) = clamp else {
                    continue;
                };
                let (axis, origin, bend) = if side == 0 {
                    (tangent, source[0], bends.first_mut().unwrap())
                } else {
                    (
                        scale(tangent, -1.),
                        source[source.len() - 1],
                        bends.last_mut().unwrap(),
                    )
                };
                let tip = if side == 0 {
                    bend.path[0]
                } else {
                    bend.path[bend.path.len() - 1]
                };
                let line = add(tip, bend.offset);
                let delta = sub(line, origin);
                if params.ends == Ends::ProjectNear && length(delta) > 4. {
                    continue;
                }
                let projection = add(origin, scale(axis, dot(delta, axis).max(0.102)));
                bend.offset = add(bend.offset, sub(projection, line));
            }
        }
    }
    pub fn points(&self, out: &mut Path) {
        out.clear();
        out.extend_from_slice(&self.start);
        for bend in &self.bends {
            out.extend(bend.path.iter().map(|&p| {
                add(
                    add(bend.anchor, scale(sub(p, bend.anchor), bend.scale)),
                    bend.offset,
                )
            }));
        }
        out.extend(self.end.iter().rev());
        debug_assert_eq!(out.len(), self.size);
    }
}
