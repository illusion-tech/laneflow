//! 用三张路网检验同一套画法：连通城区、复杂路口和信号走廊。
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, LazyLock},
};

use bevy_math::Vec3;
use laneflow_static_contract::ManeuverPathOrdinal;
use laneflow_static_network::SharedNetworkRevision;

use super::{
    district, scene_loader,
    street::{Street, line, plan::Plan, roads::Roads, signals::Signals, surface::Surface},
};

const WIDTH: f32 = district::LANE_WIDTH;
/// 车身半宽加一点余量（米）。
const BODY: f32 = 1.0;

struct Drawn {
    name: &'static str,
    revision: Arc<SharedNetworkRevision>,
    plan: Plan,
    roads: Roads,
    signals: Signals,
}

static DRAWN: LazyLock<[Drawn; 3]> = LazyLock::new(|| {
    let load = |bytes: &[u8]| scene_loader::shared_revision(bytes).unwrap();
    [
        (
            "district",
            district::network(district::Size::Small).unwrap().revision,
        ),
        (
            "junction",
            load(include_bytes!(
                "../../../../examples/data/v0.1-complex-junction.lfca"
            )),
        ),
        (
            "corridor",
            load(include_bytes!(
                "../../../../examples/data/v0.2-signalized-corridor.lfca"
            )),
        ),
    ]
    .map(|(name, revision)| {
        let Street {
            plan,
            roads,
            signals,
            ..
        } = Street::read(&revision, WIDTH).unwrap();
        Drawn {
            name,
            revision,
            plan,
            roads,
            signals,
        }
    })
});

/// 点是否在多边形轮廓之内。
fn contains(outline: &[Vec3], point: Vec3) -> bool {
    let mut is_inside = false;
    for (index, &a) in outline.iter().enumerate() {
        let b = outline[(index + 1) % outline.len()];
        if (a.z > point.z) != (b.z > point.z)
            && point.x < a.x + (b.x - a.x) * (point.z - a.z) / (b.z - a.z)
        {
            is_inside = !is_inside;
        }
    }
    is_inside
}

/// 水平面上的三角形，按 4 米一格索引。
struct Cover(BTreeMap<(i32, i32), Vec<[Vec3; 3]>>);

impl Cover {
    fn new(surfaces: &[&Surface]) -> Self {
        let mut cells: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for triangle in surfaces.iter().flat_map(|surface| surface.triangles()) {
            let [a, b, c] = triangle;
            // 竖直的墙面投到地面上只是一条线。
            if (b - a).cross(c - a).y.abs() < 1.0e-4 {
                continue;
            }
            let (low, high) = triangle
                .iter()
                .fold((Vec3::MAX, Vec3::MIN), |(low, high), &p| {
                    (low.min(p), high.max(p))
                });
            for x in Self::cell(low.x)..=Self::cell(high.x) {
                for z in Self::cell(low.z)..=Self::cell(high.z) {
                    cells.entry((x, z)).or_default().push(triangle);
                }
            }
        }
        Self(cells)
    }

    fn cell(value: f32) -> i32 {
        (value / 4.0).floor() as i32
    }

    fn covers(&self, point: Vec3) -> bool {
        let cell = (Self::cell(point.x), Self::cell(point.z));
        self.0.get(&cell).into_iter().flatten().any(|[a, b, c]| {
            let turn =
                |p: Vec3, q: Vec3| (q.x - p.x) * (point.z - p.z) - (q.z - p.z) * (point.x - p.x);
            let turns = [turn(*a, *b), turn(*b, *c), turn(*c, *a)];
            turns.iter().all(|t| *t >= -1.0e-3) || turns.iter().all(|t| *t <= 1.0e-3)
        })
    }
}

/// 沿全部车道每 2 米取一点，外加车身两侧。
/// 首尾各让出 2 厘米，路网边界上的浮点误差不算离开路面。
fn swept(plan: &Plan) -> impl Iterator<Item = (usize, Vec3)> + '_ {
    plan.lanes.iter().enumerate().flat_map(|(index, lane)| {
        let whole = line::slice(&lane.line, 0.02, line::length(&lane.line) - 0.02);
        let points = line::resample(&whole, 2.0);
        let sides: Vec<Vec3> = [-BODY, 0.0, BODY]
            .iter()
            .flat_map(|&side| line::offset(&points, side))
            .collect();
        sides.into_iter().map(move |point| (index, point))
    })
}

#[test]
fn vehicles_always_drive_on_asphalt_and_never_over_kerbs_or_islands() {
    for drawn in &*DRAWN {
        let asphalt = Cover::new(&[&drawn.roads.asphalt]);
        let raised = Cover::new(&[&drawn.roads.walks, &drawn.roads.islands]);
        for (lane, point) in swept(&drawn.plan) {
            assert!(
                asphalt.covers(point),
                "{} 车道 {lane} 离开路面：{point}",
                drawn.name
            );
            assert!(
                !raised.covers(point),
                "{} 车道 {lane} 压上路缘：{point}",
                drawn.name
            );
        }
    }
}

/// 复杂路口那张路网另有两处环路汇入，只有两条臂，按路段画。
#[test]
fn every_junction_in_the_data_gets_one_closed_outline() {
    for (drawn, expected) in DRAWN.iter().zip([20, 1, 2]) {
        assert_eq!(drawn.plan.junctions.len(), expected, "{}", drawn.name);
        assert_eq!(drawn.roads.outlines.len(), expected, "{}", drawn.name);
        for (junction, outline) in drawn.plan.junctions.iter().zip(&drawn.roads.outlines) {
            assert!(contains(outline, junction.centre), "{}", drawn.name);
            for crossing in &junction.crossings {
                let middle =
                    line::slice(&crossing.line, line::length(&crossing.line) * 0.5, f32::MAX);
                assert!(contains(outline, middle[0]), "{}", drawn.name);
            }
        }
    }
    let arms = |drawn: &Drawn| -> Vec<usize> {
        drawn
            .plan
            .junctions
            .iter()
            .map(|one| one.arms.len())
            .collect()
    };
    assert_eq!(
        arms(&DRAWN[0]).iter().filter(|count| **count == 3).count(),
        6
    );
    assert_eq!(
        arms(&DRAWN[0]).iter().filter(|count| **count == 4).count(),
        14
    );
    assert_eq!(arms(&DRAWN[2]), [4, 4]);
}

/// 灯头不多不少：每条有信号的进口车道，在数据里由哪些信号组放行，就有哪些灯头。
#[test]
fn signal_heads_match_the_signal_groups_that_release_each_lane() {
    for drawn in &*DRAWN {
        let traffic = drawn.revision.traffic();
        let mut expected = BTreeSet::new();
        for raw in 0..traffic.maneuvers().maneuver_path_count() {
            let path = traffic
                .maneuvers()
                .maneuver_path(ManeuverPathOrdinal::from_raw(raw));
            let path = path.unwrap();
            let gates = path.maneuver_gates().iter().rev();
            let mut groups = gates.filter_map(|&gate| traffic.relations().gate_signal_group(gate));
            if let Some(group) = groups.next() {
                expected.insert((path.edges()[0].index(), group.raw()));
            }
        }
        let heads = &drawn.signals.heads;
        let found: BTreeSet<_> = heads.iter().map(|head| (head.lane, head.group)).collect();
        assert_eq!(found, expected, "{}", drawn.name);
        assert_eq!(heads.len(), expected.len(), "{}", drawn.name);
        for head in heads {
            let approach = &drawn.plan.lanes[head.lane].line;
            let end = approach[approach.len() - 1];
            let ahead = line::heading(approach, approach.len() - 1);
            // 灯在停止线前方，面向来车。
            assert!((head.at - end).dot(ahead) > 5.0, "{}", drawn.name);
            assert!(head.facing.dot(ahead) < -0.99, "{}", drawn.name);
        }
    }
}

#[test]
fn surfaces_are_finite_and_flat_parts_face_up() {
    for drawn in &*DRAWN {
        for (name, surface) in [
            ("asphalt", &drawn.roads.asphalt),
            ("paint", &drawn.roads.paint),
        ] {
            assert!(!surface.indices.is_empty(), "{} {name}", drawn.name);
            assert!(surface.positions.iter().all(|point| point.is_finite()));
            assert!(
                surface.normals.iter().all(|normal| normal.y > 0.99),
                "{} {name}",
                drawn.name
            );
            for [a, b, c] in surface.triangles() {
                assert!((b - a).cross(c - a).y >= 0.0, "{} {name}", drawn.name);
            }
        }
    }
}

/// 标线都画在路面上。
#[test]
fn paint_stays_on_the_asphalt() {
    for drawn in &*DRAWN {
        let asphalt = Cover::new(&[&drawn.roads.asphalt]);
        for triangle in drawn.roads.paint.triangles() {
            let middle = triangle.iter().sum::<Vec3>() / 3.0;
            assert!(asphalt.covers(middle), "{} {middle}", drawn.name);
        }
    }
}

#[test]
fn background_keeps_clear_of_roads_and_repeats_exactly() {
    use super::street::city;
    let drawn = &DRAWN[0];
    let (low, high) = drawn
        .plan
        .lanes
        .iter()
        .flat_map(|lane| &lane.line)
        .fold((Vec3::MAX, Vec3::MIN), |(low, high), &point| {
            (low.min(point), high.max(point))
        });
    let flat = |point: Vec3| bevy_math::Vec2::new(point.x, point.z);
    let build = || city::build(&drawn.roads, flat(low), flat(high));
    let (first, second) = (build(), build());
    assert_eq!(first.buildings.positions, second.buildings.positions);
    assert_eq!(first.trees.len(), second.trees.len());
    assert!(first.buildings.indices.len() > 10_000 && first.trees.len() > 500);
    let streets = Cover::new(&[&drawn.roads.asphalt, &drawn.roads.walks]);
    for &corner in &first.buildings.positions {
        assert!(!streets.covers(corner), "楼压到街道：{corner}");
    }
}
