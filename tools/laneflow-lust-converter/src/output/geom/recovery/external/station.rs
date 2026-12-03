//! 资格初筛使用线性归并，以每个访问的折点计费。
use super::*;

pub(super) fn stations(p: &[Vec3], result: &mut Vec<f64>) -> Option<()> {
    if p.len() < 2 {
        return None;
    }
    result.clear();
    let mut total = 0.0;
    result.push(total);
    for w in p.windows(2) {
        total += norm(sub(w[1], w[0]));
        result.push(total);
    }
    for s in result.iter_mut() {
        *s /= total;
    }
    result.windows(2).all(|w| w[1] > w[0]).then_some(())
}

pub(super) fn with_rounding_bound(max: f64, p: &[Vec3]) -> f64 {
    max + p.iter().map(|p| norm(*p)).fold(0., f64::max) * f64::from(f32::EPSILON) + 0.0005
}

pub(super) fn error(p: &[Vec3], src: &[Vec3], budget: &mut Budget) -> Option<Option<f64>> {
    // 同向弧长参数下，相邻两折点间的偏差是仿射的，最坏值必在归并折点上。
    budget.take(Resource::Sampling, 3 * (p.len() + src.len()))?;
    let mut a = Vec::with_capacity(src.len());
    let mut b = Vec::with_capacity(p.len());
    if stations(src, &mut a).is_none() || stations(p, &mut b).is_none() {
        return Some(None);
    }
    let (mut i, mut j) = (1, 1);
    let mut prev = (src[0], p[0]);
    let mut max: f64 = norm(sub(prev.0, prev.1));
    while i < a.len() && j < b.len() {
        let t = a[i].min(b[j]);
        let interp = |s: &[f64], v: &[Vec3], k: usize| {
            add(
                v[k - 1],
                scale(sub(v[k], v[k - 1]), (t - s[k - 1]) / (s[k] - s[k - 1])),
            )
        };
        let x = interp(&a, src, i);
        let y = interp(&b, p, j);
        if dot(sub(x, prev.0), sub(y, prev.1)) < 0. {
            return Some(None);
        }
        max = max.max(norm(sub(x, y)));
        prev = (x, y);
        if a[i] <= t {
            i += 1
        }
        if b[j] <= t {
            j += 1
        }
    }
    Some(Some(with_rounding_bound(max, p)))
}
