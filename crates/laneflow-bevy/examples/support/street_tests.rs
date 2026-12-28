//! 用各示例的路网检验同一套画法：连通城区、复杂路口、信号走廊、小路口、停车的街道，
//! 以及新修支路前后的街道。
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, LazyLock},
};

use bevy_math::Vec3;
use laneflow_static_contract::{LaneEdgeOrdinal, ManeuverPathOrdinal};
use laneflow_static_network::SharedNetworkRevision;

use super::{
    cutover_scene, district, parking_scene, quickstart_network, scene_loader,
    street::{
        Setting, Street, line,
        plan::{Go, Plan, Turn},
        surface::Surface,
    },
    vehicle_body::VehicleBody,
};

const WIDTH: f32 = district::LANE_WIDTH;
/// 车身半宽加一点余量（米）。
const BODY: f32 = 1.0;

struct Drawn {
    name: &'static str,
    revision: Arc<SharedNetworkRevision>,
    street: Street,
}

static DRAWN: LazyLock<Vec<Drawn>> = LazyLock::new(|| {
    let load = |bytes: &[u8]| scene_loader::shared_revision(bytes).unwrap();
    let plain = [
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
        ("quickstart", quickstart_network::revision().unwrap()),
    ];
    let mut drawn: Vec<_> = plain
        .map(|(name, revision)| Drawn {
            name,
            street: Street::read(&revision, WIDTH).unwrap(),
            revision,
        })
        .into();
    let parking = parking_scene::build(parking_scene::SceneConfig::new()).unwrap();
    drawn.push(Drawn {
        name: "parking",
        street: parking.street().unwrap(),
        revision: parking.session.world().revision(),
    });
    let cutover = cutover_scene::build().unwrap();
    let before = cutover.street().unwrap();
    let mut after = before.clone();
    after.repave(&cutover.r2.root, &[]).unwrap();
    drawn.push(Drawn {
        name: "cutover R1",
        street: before,
        revision: cutover.r1.root,
    });
    drawn.push(Drawn {
        name: "cutover R2",
        street: after,
        revision: cutover.r2.root,
    });
    drawn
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
        let asphalt = Cover::new(&[&drawn.street.roads.asphalt]);
        let raised = Cover::new(&[&drawn.street.roads.walks, &drawn.street.roads.islands]);
        for (lane, point) in swept(&drawn.street.plan) {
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

/// 上一项只沿车道取点；转弯时后轮走内侧，整个车身扫过的地方更宽。
/// 这里让一辆 4.5 米的车开过每条机动路径，朝向与画面上的车用同一套推算，每走 1 米查一次车身
/// （不含后视镜，三款模型的半宽都不到 0.91 米）。
/// 信号走廊的右转半径只有 5.25 米，车身内侧会越过路缘，不到 0.25 米；这一容差只用在这些弯上。
#[test]
fn a_turning_car_keeps_its_whole_body_off_the_kerbs() {
    const LENGTH: f32 = 4.5;
    const HALF: f32 = 0.91;
    // 半径不到 6 米的弯，以及出弯后车身还没摆正的 6 米。
    let tight = |way: &[Vec3]| -> Vec<bool> {
        let mut left = 0.0;
        let mut marks = vec![false];
        for index in 1..way.len() {
            let to = (index..way.len()).find(|&to| way[to].distance(way[index]) >= 1.0);
            let turned = to.map_or(1.0, |to| {
                line::heading(way, index).dot(line::heading(way, to))
            });
            left -= way[index].distance(way[index - 1]);
            if libm::acosf(turned.clamp(-1.0, 1.0)) > 1.0 / 6.0 {
                left = 6.0;
            }
            marks.push(left > 0.0);
        }
        marks
    };
    for drawn in &*DRAWN {
        let asphalt = Cover::new(&[&drawn.street.roads.asphalt]);
        let raised = Cover::new(&[&drawn.street.roads.walks, &drawn.street.roads.islands]);
        let maneuvers = drawn.revision.traffic().maneuvers();
        for raw in 0..maneuvers.maneuver_path_count() {
            let path = maneuvers.maneuver_path(ManeuverPathOrdinal::from_raw(raw));
            let edges = path.unwrap().edges().iter();
            let mut way: Vec<_> = edges
                .flat_map(|edge| drawn.street.plan.lanes[edge.index()].line.iter().copied())
                .collect();
            way.dedup_by(|a, b| a.distance(*b) < 1.0e-3);
            let way = line::resample(&way, 0.25);
            let tight = tight(&way);
            let mut body = VehicleBody::new(LENGTH);
            for (index, &front) in way.iter().enumerate() {
                let ahead = body.follow(front, line::heading(&way, index));
                // 起点那一段，车尾还在路网外面。
                if index % 4 != 0 || index < 20 {
                    continue;
                }
                let is_over = drawn.name == "corridor" && tight[index];
                let over = if is_over { 0.25 } else { 0.0 };
                let side = line::right_of(ahead) * (HALF - over);
                for step in 0..=9 {
                    let middle = front - ahead * (0.02 + (LENGTH - 0.02) * step as f32 / 9.0);
                    for point in [middle - side, middle, middle + side] {
                        assert!(
                            asphalt.covers(point) && !raised.covers(point),
                            "{} 路径 {raw} 压上路缘：{point}",
                            drawn.name
                        );
                    }
                }
            }
        }
    }
}

/// 复杂路口那张路网另有两处环路汇入，只有两条臂，按路段画。
#[test]
fn every_junction_in_the_data_gets_one_closed_outline() {
    for (drawn, expected) in DRAWN.iter().zip([20, 1, 2]) {
        assert_eq!(
            drawn.street.plan.junctions.len(),
            expected,
            "{}",
            drawn.name
        );
        assert_eq!(
            drawn.street.roads.outlines.len(),
            expected,
            "{}",
            drawn.name
        );
        for (junction, outline) in drawn
            .street
            .plan
            .junctions
            .iter()
            .zip(&drawn.street.roads.outlines)
        {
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
            .street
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

/// 每条机动路径依次经过的停止线：在哪条车道的末端，归哪个信号组管。直接取自全部机动门，不做合并。
fn stop_lines_along_each_path(revision: &SharedNetworkRevision) -> Vec<Vec<(usize, u32)>> {
    let traffic = revision.traffic();
    let relations = traffic.relations();
    let along = |raw| {
        let path = traffic
            .maneuvers()
            .maneuver_path(ManeuverPathOrdinal::from_raw(raw));
        let gates = path.unwrap().maneuver_gates().iter();
        gates
            .filter_map(|&gate| {
                let group = relations.gate_signal_group(gate)?;
                let line = relations.maneuver_gate(gate)?.stop_line();
                let edge = (0..traffic.lane_edge_count())
                    .map(LaneEdgeOrdinal::from_raw)
                    .find(|&edge| relations.stop_line_for_edge(edge) == Some(line))?;
                Some((edge.index(), group.raw()))
            })
            .collect()
    };
    (0..traffic.maneuvers().maneuver_path_count())
        .map(along)
        .collect()
}

/// 灯不多不少：每道停止线与控制它的每个信号组，都恰好由一个灯头管。
#[test]
fn every_stop_line_has_the_lamps_that_control_it() {
    for drawn in &*DRAWN {
        let paths = stop_lines_along_each_path(&drawn.revision);
        let expected: BTreeSet<_> = paths.iter().flatten().copied().collect();
        let heads = &drawn.street.signals.heads;
        let shown = heads
            .iter()
            .flat_map(|head| head.stops.iter().map(|&lane| (lane, head.group)));
        let found: BTreeSet<_> = shown.clone().collect();
        assert_eq!(found, expected, "{}", drawn.name);
        assert_eq!(shown.count(), expected.len(), "{}", drawn.name);
        for (index, head) in heads.iter().enumerate() {
            for &lane in &head.stops {
                let lane = &drawn.street.plan.lanes[lane];
                let end = lane.line[lane.line.len() - 1];
                // 灯在它管的每道停止线前方，面向来车。
                assert!((head.at - end).dot(-head.facing) > 5.0, "{}", drawn.name);
                if !lane.is_inner {
                    let ahead = line::heading(&lane.line, lane.line.len() - 1);
                    assert!(head.facing.dot(ahead) < -0.99, "{}", drawn.name);
                }
            }
            // 同一灯架上的灯头不重叠。
            for other in &heads[..index] {
                assert!(other.at.distance(head.at) > 0.7, "{}", drawn.name);
            }
        }
    }
}

/// 经过等待区要过三道停止线、看两盏灯：前两道归准入信号组，共用一盏；尽头那道归放行信号组。
#[test]
fn a_waiting_area_has_its_own_lamp_apart_from_the_one_at_the_entry() {
    let counts = [4, 1].into_iter().chain(std::iter::repeat(0));
    for (drawn, count) in DRAWN.iter().zip(counts) {
        let mut paths = stop_lines_along_each_path(&drawn.revision);
        paths.retain(|stops| stops.len() > 1);
        assert_eq!(paths.len(), count, "{}", drawn.name);
        for stops in &paths {
            let &[entry, admission, release] = &stops[..] else {
                panic!("{} {stops:?}", drawn.name);
            };
            assert_eq!(entry.1, admission.1);
            assert_ne!(entry.1, release.1);
            assert!(!drawn.street.plan.lanes[entry.0].is_inner);
            assert!(drawn.street.plan.lanes[admission.0].is_inner);
            assert!(drawn.street.plan.lanes[release.0].is_inner);
            let mouths = drawn.street.plan.junctions.iter().flat_map(|one| &one.arms);
            let mouth = mouths
                .flat_map(|arm| &arm.mouths)
                .find(|mouth| mouth.is_entry && mouth.lane == entry.0)
                .unwrap();
            assert!(mouth.signals[&entry].goes.contains(&Go::Wait));
            assert_eq!(
                mouth.signals[&release].goes,
                BTreeSet::from([Go::Turn(Turn::Left)])
            );
            let head = |(lane, group): (usize, u32)| {
                let mut heads = drawn.street.signals.heads.iter();
                heads
                    .position(|head| head.group == group && head.stops.contains(&lane))
                    .unwrap()
            };
            assert_eq!(head(entry), head(admission));
            // 尽头的灯在进口那盏的左边，正对等待区。
            let [entry, release] =
                [entry, release].map(|one| &drawn.street.signals.heads[head(one)]);
            let left = -line::right_of(-entry.facing);
            assert!((release.at - entry.at).dot(left) > 1.0);
        }
        // 只有要看几盏灯的车道才挂牌。
        let arms = drawn.street.plan.junctions.iter().flat_map(|one| &one.arms);
        let mut mouths = arms.flat_map(|arm| &arm.mouths);
        assert_eq!(
            drawn.street.signals.marks.indices.is_empty(),
            mouths.all(|mouth| mouth.signals.len() < 2),
            "{}",
            drawn.name
        );
    }
}

#[test]
fn surfaces_are_finite_and_flat_parts_face_up() {
    for drawn in &*DRAWN {
        for (name, surface) in [
            ("asphalt", &drawn.street.roads.asphalt),
            ("paint", &drawn.street.roads.paint),
        ] {
            // 单车道的街道没有标线。
            if name == "asphalt" || !drawn.street.plan.junctions.is_empty() {
                assert!(!surface.indices.is_empty(), "{} {name}", drawn.name);
            }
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

/// 路缘外面都接着人行道，拐角和分岔的尖端也不缺一块；只有车库和园区的坡道通到楼里。
#[test]
fn every_kerb_has_a_walk_behind_it() {
    for drawn in &*DRAWN {
        let roads = &drawn.street.roads;
        let walks = Cover::new(&[&roads.walks]);
        for kerb in &roads.kerbs {
            for (pair, outer) in kerb.line.windows(2).zip(kerb.outer.windows(2)) {
                let ahead = (pair[1] - pair[0]).normalize_or_zero();
                let middle = pair[0].midpoint(pair[1]);
                let is_drive = pair.iter().zip(outer).all(|(a, b)| a.distance(*b) < 0.01);
                if is_drive {
                    continue;
                }
                let behind = middle + line::right_of(ahead) * kerb.side * 0.1;
                assert!(walks.covers(behind), "{} {behind}", drawn.name);
            }
        }
    }
}

/// 标线都画在路面上。
#[test]
fn paint_stays_on_the_asphalt() {
    for drawn in &*DRAWN {
        let asphalt = Cover::new(&[&drawn.street.roads.asphalt]);
        for triangle in drawn.street.roads.paint.triangles() {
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
        .street
        .plan
        .lanes
        .iter()
        .flat_map(|lane| &lane.line)
        .fold((Vec3::MAX, Vec3::MIN), |(low, high), &point| {
            (low.min(point), high.max(point))
        });
    let flat = |point: Vec3| bevy_math::Vec2::new(point.x, point.z);
    let build = || {
        city::build(
            &[&drawn.street.roads],
            flat(low),
            flat(high),
            &Setting::default(),
        )
    };
    let (first, second) = (build(), build());
    assert_eq!(first.buildings.positions, second.buildings.positions);
    assert_eq!(first.trees.len(), second.trees.len());
    assert!(
        first.buildings.indices.len() > 10_000
            && first.trees.len() + first.street_trees.len() > 500
    );
    let streets = Cover::new(&[&drawn.street.roads.asphalt, &drawn.street.roads.walks]);
    for &corner in &first.buildings.positions {
        assert!(!streets.covers(corner), "楼压到街道：{corner}");
    }
}
