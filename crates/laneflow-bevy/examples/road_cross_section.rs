//! 显示同一修订的车道路幅、设施带和有限命名边界。
#[path = "support/cross_section_geometry.rs"]
mod geometry;
#[path = "support/cross_section_scene.rs"]
mod scene;

use bevy::{asset::RenderAssetUsages, mesh::PrimitiveTopology, prelude::*};
use std::{error::Error, path::Path};

fn main() -> Result<AppExit, Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let path = args.next();
    let corridor = args.next().map(|s| s.parse()).transpose()?;
    let frame = args.next().map(|s| s.parse()).transpose()?;
    if args.next().is_some() {
        return Err("用法：road_cross_section [LFCA [走廊序号 [框架序号]]]".into());
    }
    let root = scene::revision(path.as_deref().map(Path::new))?;
    use laneflow_static_contract::{EntityKind, RoadCorridorOrdinal};
    let corridor = corridor
        .or_else(|| {
            (0..root.identity().entity_count(EntityKind::RoadCorridor)).find(|&c| {
                !root
                    .station_mapping()
                    .surface_spans(RoadCorridorOrdinal::from_raw(c))
                    .is_empty()
            })
        })
        .ok_or("路网没有完整横断面")?;
    let row = root
        .station_mapping()
        .surface_spans(RoadCorridorOrdinal::from_raw(corridor))
        .first()
        .ok_or("走廊没有完整横断面")?;
    let surface = scene::bind(&root, corridor, frame.unwrap_or(row.frame.index() as u32))?;
    let scene = geometry::build(&surface).ok_or("路面截面数据不完整")?;
    let mut app = App::new();
    if scene.lanes.is_empty() && scene.facilities.is_empty() {
        return Err("没有可绘制的共享截面".into());
    }
    app.add_plugins(DefaultPlugins)
        .insert_resource(PreparedScene(scene))
        .add_systems(Startup, spawn_scene);
    Ok(app.run())
}

#[derive(Resource)]
struct PreparedScene(geometry::DisplayGeometry);

fn spawn_scene(world: &mut World) {
    let PreparedScene(scene) = world.remove_resource().expect("已准备共享截面");
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for (points, color, topology) in [
        (
            scene.lanes,
            Color::srgb(0.23, 0.28, 0.32),
            PrimitiveTopology::TriangleList,
        ),
        (
            scene.facilities,
            Color::srgb(0.22, 0.52, 0.32),
            PrimitiveTopology::TriangleList,
        ),
        (
            scene.obstacles,
            Color::srgb(0.91, 0.60, 0.24),
            PrimitiveTopology::TriangleList,
        ),
        (scene.rules, Color::WHITE, PrimitiveTopology::LineList),
    ] {
        if points.is_empty() {
            continue;
        }
        for &p in &points {
            min = min.min(p);
            max = max.max(p);
        }
        let mesh = Mesh::new(topology, RenderAssetUsages::default()).with_inserted_attribute(
            Mesh::ATTRIBUTE_POSITION,
            points.iter().map(|p| p.to_array()).collect::<Vec<_>>(),
        );
        let mesh = world.resource_mut::<Assets<Mesh>>().add(mesh);
        let material = world
            .resource_mut::<Assets<StandardMaterial>>()
            .add(StandardMaterial {
                base_color: color,
                unlit: true,
                cull_mode: None,
                depth_bias: if topology == PrimitiveTopology::LineList {
                    1.
                } else {
                    0.
                },
                ..default()
            });
        world.spawn((Mesh3d(mesh), MeshMaterial3d(material)));
    }
    let center = (min + max) * 0.5;
    let distance = (max - min).length().max(1.);
    world.spawn((
        Camera3d::default(),
        Transform::from_translation(center + Vec3::new(0.6, 1., 0.6) * distance)
            .looking_at(center, Vec3::Y),
    ));
}
