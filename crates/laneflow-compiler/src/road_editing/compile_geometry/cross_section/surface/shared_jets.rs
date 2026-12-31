//! G1 隔离对照。只在编译器单元测试中尝试共用水平二阶导数。
use crate::declaration::{AuthoringCurveSegmentDeclaration, AuthoringCurveSegmentGeometry};
use crate::road_editing::RoadEditingCurveSegmentGeometry;

#[derive(Clone, Copy)]
enum Endpoint {
    Radius(f64),
    Curvature(f64),
}

impl Endpoint {
    // 半径相邻的两个 binary64 数可能有同一个舍入倒数。保留来源给出的量，
    // 只有异种表示相接时才做换算，且必须能沿两个方向还原原始输入。
    fn agrees(self, other: Self) -> bool {
        match (self, other) {
            (Self::Radius(a), Self::Radius(b)) | (Self::Curvature(a), Self::Curvature(b)) => a == b,
            (Self::Radius(r), Self::Curvature(k)) | (Self::Curvature(k), Self::Radius(r)) => {
                k != 0. && 1. / r == k && 1. / k == r
            }
        }
    }
}

fn endpoints(s: &AuthoringCurveSegmentDeclaration) -> Option<([Endpoint; 2], f64)> {
    let AuthoringCurveSegmentGeometry::Native { input, .. } = &s.geometry else {
        return None;
    };
    match *input {
        RoadEditingCurveSegmentGeometry::CircularArc {
            signed_radius_meters,
            grade,
            ..
        } => Some(([Endpoint::Radius(signed_radius_meters); 2], grade)),
        RoadEditingCurveSegmentGeometry::Clothoid {
            start_curvature_per_meter,
            end_curvature_per_meter,
            grade,
            ..
        } => Some((
            [start_curvature_per_meter, end_curvature_per_meter].map(Endpoint::Curvature),
            grade,
        )),
        _ => None,
    }
}

pub(super) fn eligible(
    segments: &[AuthoringCurveSegmentDeclaration],
    i: usize,
    internal: bool,
) -> bool {
    let Some(([start, _], grade)) = endpoints(&segments[i]) else {
        return false;
    };
    if internal {
        // 同一原生段内的强制切点和编制器细分点。
        return true;
    }
    // 跨原生段时入口朝向由构造继承，显式平顺和数值准入均为必要条件。
    let Some(([_, end], previous_grade)) = i.checked_sub(1).and_then(|n| endpoints(&segments[n]))
    else {
        return false;
    };
    segments[i].smooth_entry && previous_grade == grade && end.agrees(start)
}

#[test]
fn a_rounded_reciprocal_is_not_a_unique_source_radius() {
    use Endpoint::{Curvature, Radius};
    let r = 27_f64;
    let adjacent = r.next_up();
    let k = 1. / r;
    assert_eq!(k, 1. / adjacent);
    assert!(Radius(r).agrees(Curvature(k)));
    assert!(!Radius(r).agrees(Radius(adjacent)));
    assert!(!Radius(adjacent).agrees(Curvature(k)));
    assert!(!Curvature(k).agrees(Radius(adjacent)));
    assert!(!Curvature(k).agrees(Curvature(k.next_up())));
}
