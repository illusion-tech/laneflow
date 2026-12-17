//! 固定端点三次过渡与来源折点的相切圆角。
use super::*;

pub(super) const RAD: f64 = std::f64::consts::PI / 180.;
fn signed(a: Vec3, b: Vec3) -> f64 {
    libm::atan2(a[0] * b[2] - a[2] * b[0], a[0] * b[0] + a[2] * b[2])
}
// 输入在搜索前已校验全部来源弦非零。
fn normalized(a: Vec3) -> Vec3 {
    scale(a, 1. / norm(a))
}
pub(super) fn quant(p: Vec3) -> Vec3 {
    quantize_vec3(p).map(f64::from)
}

pub(super) fn verify(
    p: &[Vec3],
    d: Option<Vec3>,
    e: Option<Vec3>,
    budget: &mut Budget,
) -> Option<bool> {
    let mut prev = d;
    for (i, w) in p.windows(2).enumerate() {
        budget.take(Resource::Sampling, 1)?;
        let dir = sub(quant(w[1]), quant(w[0]));
        if norm(dir) <= 0.10003
            || prev.is_some_and(|from| {
                signed(from, dir).abs() > (if i == 0 { 0.949 } else { 1.947 }) * RAD
            })
        {
            return Some(false);
        }
        prev = Some(dir);
    }
    Some(
        prev.zip(e)
            .is_none_or(|(a, b)| signed(a, b).abs() < 0.949 * RAD),
    )
}

pub(super) fn ramps(a: Vec3, b: Vec3, d: Option<Vec3>, budget: &mut Budget) -> Option<Vec<Path>> {
    let u = normalized(sub(b, a));
    let Some(d) = d.filter(|v| signed(*v, u).abs() >= 0.90 * RAD) else {
        return Some(vec![vec![a]]);
    };
    let len = norm(sub(b, a));
    let mut out = Vec::new();
    for h in [
        0.22, 0.30, 0.4, 0.5, 0.65, 0.8, 1., 1.25, 1.5, 1.85, 2.2, 2.8, 3.5, 4.5, 5.5, 7.0, 9.0,
    ] {
        if h > len - 0.11 {
            break;
        }
        let end = add(a, scale(u, h));
        let cubic = [a, add(a, scale(d, h / 3.)), sub(end, scale(u, h / 3.)), end];
        // 导数的三个控制向量沿来源方向投影为正，整个端部三次曲线沿来源方向前进。
        if cubic.windows(2).any(|w| dot(sub(w[1], w[0]), u) <= 0.) {
            continue;
        }
        for n in 2..=(h / 0.101_f64).floor() as usize {
            budget.take(Resource::Attempts, 1)?;
            budget.take(Resource::Sampling, n)?;
            let mut p = Vec::with_capacity(n + 1);
            p.push(a);
            let mut pass = true;
            for k in 1..=n {
                let t = k as f64 / n as f64;
                let q = 1. - t;
                // 固定乘加次序，端部两组控制点分别累加。
                let mut v = add(
                    add(scale(a, q * q * q), scale(cubic[1], 3. * t * q * q)),
                    add(scale(cubic[2], 3. * t * t * q), scale(end, t * t * t)),
                );
                v[1] = a[1];
                let ctrls = restricted(cubic, (k - 1) as f64 / n as f64, t);
                let from = quant(*p.last().unwrap());
                let to = quant(v);
                // 逐子曲线用控制多边形界住到实际量化弦的最大偏差。
                if quality::chord_error(ctrls, from, to) > CHORD_ERROR_METERS {
                    pass = false;
                    break;
                }
                p.push(v);
            }
            if pass && verify(&p, Some(d), Some(u), budget)? {
                out.push(p);
                break;
            }
        }
    }
    Some(out)
}

pub(super) fn pieces(p: &[Vec3], radius: Radius, budget: &mut Budget) -> Option<Option<Vec<Path>>> {
    let (cutoff, step, chord, floor) = match radius {
        Radius::Minimum { radius_m } => (1.87, 1.88, 0.102, radius_m),
        Radius::SourceAngle {
            step_degrees,
            chord_m,
        } => (step_degrees, step_degrees, chord_m, 0.),
    };
    let mut out = Vec::new();
    let mut points = 2; // 首末端各至少占一个点。
    for w in p.windows(3) {
        budget.take(Resource::Sampling, 1)?;
        let (u, v) = (normalized(sub(w[1], w[0])), normalized(sub(w[2], w[1])));
        let a = signed(u, v);
        let turn = a.abs();
        if turn < cutoff * RAD {
            points += 1;
            budget.take(Resource::CandidatePoints, points)?;
            out.push(vec![w[1]]);
            continue;
        }
        if turn > std::f64::consts::PI - 0.001 {
            return Some(None);
        }
        let n = (turn / (step * RAD)).ceil() as usize;
        let theta = turn / n as f64;
        let r = floor.max(chord / (2. * libm::sin(theta / 2.)));
        let back = r * libm::tan(turn / 2.);
        if back >= norm(sub(w[1], w[0])).min(norm(sub(w[2], w[1]))) {
            return Some(None);
        }
        let start = sub(w[1], scale(u, back));
        let end = add(w[1], scale(v, back));
        let center = add(start, scale([-u[2], 0., u[0]], a.signum() * r));
        let ray = sub(start, center);
        points += n + 1;
        budget.take(Resource::CandidatePoints, points)?;
        budget.take(Resource::Sampling, n + 1)?;
        let mut path = vec![start];
        for i in 1..n {
            let (s, c) = libm::sincos(a * i as f64 / n as f64);
            path.push(add(
                center,
                [ray[0] * c - ray[2] * s, 0., ray[0] * s + ray[2] * c],
            ));
        }
        path.push(end);
        let rounding = path
            .iter()
            .map(|&v| norm(sub(quant(v), v)))
            .fold(0., f64::max);
        let error = r * (1. - libm::cos(theta / 2.)) + rounding;
        if error > CHORD_ERROR_METERS {
            return Some(None);
        }

        out.push(path);
    }
    Some(Some(out))
}
