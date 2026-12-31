//! 窗口部分：搭街景、摆车辆，按宿主给出的状态显示和隐藏它们。
use bevy::{camera::visibility::VisibilitySystems, light::NotShadowCaster, prelude::*};
use laneflow_bevy::LaneFlowSession;
use laneflow_runtime::ParkingSpaceState;
use laneflow_static_contract::ParkingSpaceOrdinal;

use super::{
    orbit::{Orbit, Shot},
    parking_host::{Fleet, Present, Presentation, Summary, VehicleSlot},
    parking_scene::{MARGIN, Role},
    parking_script::Script,
    stage::{
        self,
        caption::Caption,
        cars::Garage,
        look::{Palette, Tint},
        pin::{self, Pin},
        scenery,
    },
    street::{Street, roads::PAINT_Y, surface::Surface},
};

pub(super) const HINTS: &str = "1 street    2 the car that parks at the curb    3 the car that parks in the garage    N light or dark    drag to pan, right-drag to turn, scroll to zoom";
/// 泊位里的色块四周让出的边（米）。
const FILL_INSET: f32 = 0.25;

/// 泊位里的色块；泊位被预留、车还没到时显示。
#[derive(Component)]
struct Fill(ParkingSpaceOrdinal);

/// 车辆的实体，不含标记。
type Car = (With<VehicleSlot>, Without<Pin>);

#[derive(Resource)]
struct Shots {
    street: Shot,
    /// 停在路边的车和停进车库的车，后一辆用强调色标出。
    slots: [usize; 2],
    /// 镜头跟着上面的哪一辆。
    followed: Option<usize>,
}

/// 启动前算好的色块，布景时取走。
#[derive(Resource)]
struct Fills(Vec<(ParkingSpaceOrdinal, Surface)>);

pub(super) fn install(app: &mut App, street: Street) {
    let shots = Shots {
        street: Shot::whole(street.low + MARGIN, street.high - MARGIN, 0.4),
        slots: [Role::Explicit, Role::Virtual].map(|role| {
            let actors = &app.world().resource::<Script>().actors;
            let slot = actors.iter().position(|actor| actor.role == role);
            slot.expect("脚本里有这两辆车")
        }),
        followed: None,
    };
    let fills = street.plan.bays.iter().map(|bay| {
        let middle = bay.corners.iter().sum::<Vec3>() * 0.25;
        let inner = bay.corners.map(|corner| {
            let inward = (middle - corner).normalize() * FILL_INSET * std::f32::consts::SQRT_2;
            corner + inward + Vec3::Y * PAINT_Y
        });
        let mut fill = Surface::default();
        fill.polygon(&inner, Vec3::Y);
        (bay.space, fill)
    });
    let fills = Fills(fills.collect());
    let orbit = Orbit::new(shots.street, street.low, street.high);
    stage::install(app, street, orbit, HINTS);
    app.insert_resource(shots)
        .insert_resource(fills)
        .add_systems(Startup, setup.after(stage::Built))
        .add_systems(Update, fly.before(stage::Framed))
        .configure_sets(PostUpdate, stage::Placed.after(Present))
        .add_systems(
            PostUpdate,
            (
                (show_fills, track.after(show_cars)).in_set(stage::Placed),
                (write_caption.in_set(stage::Captioned), log).after(Present),
            ),
        );
    install_visibility(app);
}

/// 必须先于可见性传播，否则这一帧的显示与隐藏要到下一帧才进入渲染。
fn install_visibility(app: &mut App) {
    app.add_systems(
        PostUpdate,
        show_cars
            .after(Present)
            .before(VisibilitySystems::VisibilityPropagate),
    );
}

fn setup(
    mut commands: Commands,
    fleet: Res<Fleet>,
    fills: Res<Fills>,
    mut palette: ResMut<Palette>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) -> Result {
    let length = fleet.vehicle_length;
    let garage = Garage::new(length, &mut meshes, &mut materials, &mut palette)?;
    commands.entity(fleet.root).insert(Visibility::default());
    for (slot, &entity) in fleet.entities.iter().enumerate() {
        // 收到第一批位姿才显示，不闪现初始 Transform。
        commands.entity(entity).insert(Visibility::Hidden);
        garage.dress(&mut commands, entity, slot);
    }
    commands.insert_resource(garage);
    let accent = palette.flat(Tint::Accent, &mut materials);
    for (space, fill) in &fills.0 {
        commands.spawn((
            Fill(*space),
            Mesh3d(meshes.add(scenery::mesh(fill))),
            MeshMaterial3d(accent.clone()),
            NotShadowCaster,
            Visibility::Hidden,
        ));
    }
    for is_accent in [true, false] {
        pin::spawn(
            &mut commands,
            &mut meshes,
            &mut materials,
            &mut palette,
            is_accent,
        );
    }
    Ok(())
}

fn fly(
    keys: Res<ButtonInput<KeyCode>>,
    mut shots: ResMut<Shots>,
    fleet: Res<Fleet>,
    vehicles: Query<&Transform, Without<Orbit>>,
    mut cameras: Query<&mut Orbit>,
) -> Result {
    let mut orbit = cameras.single_mut()?;
    if keys.just_pressed(KeyCode::Digit1) {
        shots.followed = None;
        orbit.fly_to(shots.street);
    }
    let cars = [(KeyCode::Digit2, 0), (KeyCode::Digit3, 1)];
    if let Some((_, index)) = cars.into_iter().find(|(key, _)| keys.just_pressed(*key)) {
        let slot = shots.slots[index];
        shots.followed = Some(slot);
        let car = vehicles.get(fleet.entities[slot])?;
        orbit.follow(car.translation, *car.forward());
    }
    Ok(())
}

fn show_cars(
    presentation: Res<Presentation>,
    mut vehicles: Query<(&VehicleSlot, &mut Visibility)>,
) {
    for (slot, mut visibility) in &mut vehicles {
        visibility.set_if_neq(shown(presentation.visible[slot.0]));
    }
}

fn show_fills(session: Res<LaneFlowSession>, mut fills: Query<(&Fill, &mut Visibility)>) {
    for (fill, mut visibility) in &mut fills {
        let state = session.world().parking_space_state(fill.0);
        let is_reserved = matches!(state, Some(ParkingSpaceState::Reserved(_)));
        visibility.set_if_neq(shown(is_reserved));
    }
}

/// 镜头跟着选中的车，标记跟着两辆车；停进车库的车看不见，标记也收起来。
fn track(
    shots: Res<Shots>,
    fleet: Res<Fleet>,
    vehicles: Query<(&Transform, &Visibility), Car>,
    mut cameras: Query<&mut Orbit>,
    mut pins: Query<(&Pin, &mut Transform, &mut Visibility)>,
) -> Result {
    if let Some(slot) = shots.followed {
        let (vehicle, _) = vehicles.get(fleet.entities[slot])?;
        let mut orbit = cameras.single_mut()?;
        orbit.track(vehicle.translation, *vehicle.forward());
    }
    for (pin, mut place, mut is_shown) in &mut pins {
        let slot = shots.slots[usize::from(pin.is_accent)];
        let (vehicle, &visibility) = vehicles.get(fleet.entities[slot])?;
        *place = pin::above(vehicle, fleet.vehicle_length);
        is_shown.set_if_neq(visibility);
    }
    Ok(())
}

fn shown(is_shown: bool) -> Visibility {
    if is_shown {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    }
}

pub(super) fn write_caption(summary: Res<Summary>, mut text: Query<&mut Text, With<Caption>>) {
    let Some(summary) = &summary.current else {
        return;
    };
    for mut text in &mut text {
        text.set_if_neq(Text(summary.hud()));
    }
}

/// 有车换了阶段或命令被拒时写一行。
fn log(summary: Res<Summary>, mut last: Local<String>) {
    let Some(summary) = &summary.current else {
        return;
    };
    let line = summary.log();
    if *last != line {
        println!("tick={} {line}", summary.tick);
        *last = line;
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use bevy::{
        camera::visibility::VisibilityPlugin,
        ecs::schedule::Schedules,
        mesh::skinning::SkinnedMeshInverseBindposes,
        time::{TimePlugin, TimeUpdateStrategy},
        transform::TransformPlugin,
    };

    use super::super::{
        parking_host as host,
        parking_scene::{self, SceneConfig},
    };
    use super::*;

    #[test]
    fn visibility_and_hud_follow_the_summary_in_the_same_frame() {
        let mut app = App::new();
        app.add_plugins((
            TimePlugin,
            TransformPlugin,
            AssetPlugin::default(),
            VisibilityPlugin,
        ))
        .init_asset::<Mesh>()
        .init_asset::<SkinnedMeshInverseBindposes>()
        .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_millis(
            16,
        )));
        let scene = parking_scene::build(SceneConfig {
            laps: 2,
            dwell_ticks: 30,
        })
        .unwrap();
        host::install(&mut app, scene).unwrap();
        install_visibility(&mut app);
        app.add_systems(
            PostUpdate,
            write_caption
                .after(Present)
                .before(bevy::ui::UiSystems::Prepare),
        );
        let hud = app.world_mut().spawn((Text::new(""), Caption)).id();
        let root = app.world().resource::<Fleet>().root;
        let entities = app.world().resource::<Fleet>().entities.clone();
        app.world_mut()
            .entity_mut(root)
            .insert(Visibility::default());
        for &entity in &entities {
            app.world_mut()
                .entity_mut(entity)
                .insert(Visibility::Hidden);
        }
        let mut changes = 0;
        let mut previous = vec![false; entities.len()];
        for _ in 0..1_500 {
            app.update();
            let world = app.world();
            assert!(world.resource::<host::Health>().failure.is_none());
            let visible = &world.resource::<Presentation>().visible;
            for (slot, &entity) in entities.iter().enumerate() {
                // 被移除的实体已销毁；其余实体本帧必须已传播到位。
                if let Some(inherited) = world.get::<InheritedVisibility>(entity) {
                    assert_eq!(inherited.get(), visible[slot]);
                }
            }
            changes += usize::from(previous != *visible);
            previous.clone_from(visible);
            let summary = world.resource::<Summary>().current.as_ref().unwrap();
            assert_eq!(world.get::<Text>(hud).unwrap().0, summary.hud());
        }
        // 至少包含首帧显示、虚拟车隐藏和重现。
        assert!(changes >= 3, "changes={changes}");
    }

    fn install(app: &mut App) {
        let scene = parking_scene::build(SceneConfig::new()).unwrap();
        let street = scene.street().unwrap();
        host::install(app, scene).unwrap();
        super::install(app, street);
    }

    #[test]
    fn the_first_frame_shows_its_own_numbers() {
        stage::testing::assert_captioned(install, |world| {
            world.resource::<Summary>().current.as_ref().unwrap().hud()
        });
    }

    #[test]
    fn the_fills_and_the_pin_are_in_place_before_the_frame_is_drawn() {
        stage::testing::assert_placed(install, show_fills);
        stage::testing::assert_placed(install, track);
    }

    /// 上一个测试只覆盖调度器恰好选中的一种顺序；反向约束成环才说明顺序是强制的。
    #[test]
    fn show_cars_is_ordered_before_visibility_propagation() {
        let mut ordered = App::new();
        install_visibility(&mut ordered);
        let mut reversed = App::new();
        install_visibility(&mut reversed);
        reversed.configure_sets(
            PostUpdate,
            VisibilitySystems::VisibilityPropagate.before(show_cars),
        );
        let build = |app: &mut App| {
            let world = app.world_mut();
            let mut schedule = world
                .resource_mut::<Schedules>()
                .remove(PostUpdate)
                .unwrap();
            schedule.initialize(world).is_ok()
        };
        assert!(build(&mut ordered));
        assert!(!build(&mut reversed));
    }
}
