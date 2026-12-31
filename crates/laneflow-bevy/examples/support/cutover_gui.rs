//! 窗口部分：搭街景、摆车辆；换了路网就在同一帧重新铺路。
use bevy::{asset::AssetEventSystems, camera::visibility::VisibilitySystems, prelude::*};

use super::{
    cutover_host::{
        Cutover, Fleet, Present, Presentation, RoadData, SPUR_SLOT, Summary, VehicleSlot,
    },
    cutover_scene::MARGIN,
    orbit::{Orbit, Shot},
    stage::{
        self,
        caption::Caption,
        cars::Garage,
        look::Palette,
        pin::{self, Pin},
        scenery::Props,
    },
};

const HINTS: &str = "C switch the road network    1 whole street    2 follow a car    N light or dark    drag to pan, right-drag to turn, scroll to zoom";
/// 被跟随的环路车；它起步就在 `north` 上，换路网时位置跟着新的路变。
const FOLLOWED: usize = 2;

/// 车辆的实体，不含标记。
type Car = (With<VehicleSlot>, Without<Pin>);

#[derive(Resource)]
struct Whole(Shot);

pub(super) fn install(app: &mut App) {
    let street = app.world().resource::<RoadData>().street.clone();
    // 从西南看，支路尽头的门正对着镜头。
    let whole = Shot::whole(street.low + MARGIN, street.high - MARGIN, -0.4);
    let orbit = Orbit::new(whole, street.low, street.high);
    stage::install(app, street, orbit, HINTS);
    app.insert_resource(Whole(whole))
        .add_systems(Startup, setup.after(stage::Built))
        .add_systems(Update, (request_on_key, fly.before(stage::Framed)))
        .configure_sets(PostUpdate, stage::Placed.after(Present))
        .add_systems(
            PostUpdate,
            (
                track.after(show_cars).in_set(stage::Placed),
                (write_caption.in_set(stage::Captioned), log).after(Present),
            ),
        );
    install_presentation(app);
}

/// 必须先于可见性传播和网格上传，否则这一帧的车和路要到下一帧才进入渲染。
fn install_presentation(app: &mut App) {
    app.add_systems(
        PostUpdate,
        (
            show_cars.before(VisibilitySystems::VisibilityPropagate),
            repave
                .before(AssetEventSystems)
                .before(VisibilitySystems::CalculateBounds),
        )
            .after(Present),
    );
}

fn setup(
    mut commands: Commands,
    fleet: Res<Fleet>,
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

/// 请求在下一帧的行政阶段执行；请求在途时按键被忽略。
fn request_on_key(keys: Res<ButtonInput<KeyCode>>, mut cutover: ResMut<Cutover>) {
    if keys.just_pressed(KeyCode::KeyC) {
        cutover.request();
    }
}

fn fly(
    keys: Res<ButtonInput<KeyCode>>,
    whole: Res<Whole>,
    fleet: Res<Fleet>,
    vehicles: Query<&Transform, Without<Orbit>>,
    mut cameras: Query<&mut Orbit>,
) -> Result {
    let mut orbit = cameras.single_mut()?;
    if keys.just_pressed(KeyCode::Digit1) {
        orbit.fly_to(whole.0);
    } else if keys.just_pressed(KeyCode::Digit2) {
        let car = vehicles.get(fleet.entities[FOLLOWED])?;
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

fn shown(is_shown: bool) -> Visibility {
    if is_shown {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    }
}

/// 换了路网就按新的街景重新铺路；楼和地面不动。
fn repave(road: Res<RoadData>, mut paved: Local<u64>, mut props: Props) {
    if *paved != road.version {
        *paved = road.version;
        props.pave(&road.street);
    }
}

/// 镜头跟着选中的环路车。它的标记用强调色，支路上那辆的用墨色。
fn track(
    fleet: Res<Fleet>,
    vehicles: Query<(&Transform, &Visibility), Car>,
    mut cameras: Query<&mut Orbit>,
    mut pins: Query<(&Pin, &mut Transform, &mut Visibility)>,
) -> Result {
    for (pin, mut place, mut is_shown) in &mut pins {
        let slot = if pin.is_accent { FOLLOWED } else { SPUR_SLOT };
        let (vehicle, &visibility) = vehicles.get(fleet.entities[slot])?;
        *place = pin::above(vehicle, fleet.vehicle_length);
        is_shown.set_if_neq(visibility);
        if pin.is_accent {
            let mut orbit = cameras.single_mut()?;
            orbit.track(vehicle.translation, *vehicle.forward());
        }
    }
    Ok(())
}

pub(super) fn write_caption(summary: Res<Summary>, mut text: Query<&mut Text, With<Caption>>) {
    let Some(summary) = &summary.current else {
        return;
    };
    for mut text in &mut text {
        text.set_if_neq(Text(summary.hud()));
    }
}

/// 切换、被拒或支路车走完时写一行。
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
    use std::{collections::BTreeSet, time::Duration};

    use bevy::{
        camera::visibility::VisibilityPlugin,
        ecs::schedule::Schedules,
        mesh::skinning::SkinnedMeshInverseBindposes,
        time::{TimePlugin, TimeUpdateStrategy},
        transform::TransformPlugin,
    };

    use super::super::{cutover_host as host, cutover_scene as scene, stage::scenery::Paving};
    use super::*;

    #[test]
    fn visibility_road_and_hud_follow_the_summary_in_the_same_frame() {
        let mut app = App::new();
        app.add_plugins((
            TimePlugin,
            TransformPlugin,
            AssetPlugin::default(),
            VisibilityPlugin,
        ))
        .init_asset::<Mesh>()
        .init_asset::<StandardMaterial>()
        .init_resource::<Palette>()
        .init_asset::<SkinnedMeshInverseBindposes>()
        .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_millis(
            16,
        )));
        host::install(&mut app, scene::build().unwrap(), vec![60, 400, 800, 1_200]).unwrap();
        install_presentation(&mut app);
        app.add_systems(PostUpdate, write_caption.after(Present));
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
        let mut previous = false;
        let mut version = 0;
        let mut paving_before = BTreeSet::new();
        for _ in 0..1_500 {
            app.update();
            let world = app.world();
            assert!(world.resource::<host::Health>().failure.is_none());
            let visible = &world.resource::<Presentation>().visible;
            for (slot, &entity) in entities.iter().enumerate() {
                let inherited = world.get::<InheritedVisibility>(entity).unwrap();
                assert_eq!(inherited.get(), visible[slot]);
            }
            changes += usize::from(previous != visible[SPUR_SLOT]);
            previous = visible[SPUR_SLOT];
            let road = world.resource::<RoadData>();
            let summary = world.resource::<Summary>().current.as_ref().unwrap();
            assert_eq!(summary.revision_id, road.revision);
            assert_eq!(world.get::<Text>(hud).unwrap().0, summary.hud());
            if road.version != version {
                version = road.version;
                let paved = paving(&mut app);
                assert!(!paved.is_empty() && paved.is_disjoint(&paving_before));
                paving_before = paved;
            }
        }
        // 两次进入 `R2` 和两次回切，每次都改变代理实体的可见性。
        assert_eq!(changes, 4);
        assert_eq!(app.world().resource::<Cutover>().successes, 4);
        assert_eq!(version, 4);
    }

    /// 场景里现有的铺装。其中的路面必须就是当前修订的路面。
    fn paving(app: &mut App) -> BTreeSet<Entity> {
        let mut paving = app
            .world_mut()
            .query_filtered::<(Entity, &Mesh3d), With<Paving>>();
        let world = app.world();
        let street = &world.resource::<RoadData>().street;
        let asphalt = street.roads.asphalt.positions.iter();
        let asphalt: Vec<_> = asphalt.map(|point| point.to_array()).collect();
        let meshes = world.resource::<Assets<Mesh>>();
        let is_asphalt = |shape: &Mesh3d| {
            let mesh = meshes.get(&shape.0).unwrap();
            let points = mesh.attribute(Mesh::ATTRIBUTE_POSITION).unwrap();
            points.as_float3().unwrap() == asphalt
        };
        let current = paving.iter(world).filter(|(_, shape)| is_asphalt(shape));
        assert_eq!(current.count(), 1);
        paving.iter(world).map(|(entity, _)| entity).collect()
    }

    #[test]
    fn key_press_requests_a_cutover_for_the_next_frame() {
        let mut app = App::new();
        app.add_plugins(TimePlugin)
            .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::ZERO))
            .init_resource::<ButtonInput<KeyCode>>()
            .add_systems(Update, request_on_key);
        host::install(&mut app, scene::build().unwrap(), Vec::new()).unwrap();
        app.update();
        assert_eq!(app.world().resource::<Cutover>().pending, None);
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .press(KeyCode::KeyC);
        app.update();
        let target = Some(scene::RevisionName::R2);
        assert_eq!(app.world().resource::<Cutover>().pending, target);
        assert_eq!(app.world().resource::<Cutover>().successes, 0);
        app.world_mut()
            .resource_mut::<ButtonInput<KeyCode>>()
            .clear();
        app.update();
        let cutover = app.world().resource::<Cutover>();
        assert_eq!(cutover.current, scene::RevisionName::R2);
        assert_eq!(cutover.pending, None);
        assert_eq!(cutover.successes, 1);
    }

    fn install(app: &mut App) {
        host::install(app, scene::build().unwrap(), Vec::new()).unwrap();
        super::install(app);
    }

    #[test]
    fn the_first_frame_shows_its_own_numbers() {
        stage::testing::assert_captioned(install, |world| {
            world.resource::<Summary>().current.as_ref().unwrap().hud()
        });
    }

    #[test]
    fn the_pins_are_in_place_before_the_frame_is_drawn() {
        stage::testing::assert_placed(install, track);
    }

    /// 上一个测试只覆盖调度器恰好选中的一种顺序；反向约束成环才说明顺序是强制的。
    #[test]
    fn show_cars_is_ordered_before_visibility_propagation() {
        let mut ordered = App::new();
        install_presentation(&mut ordered);
        let mut reversed = App::new();
        install_presentation(&mut reversed);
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
