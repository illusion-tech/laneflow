//! 窗口部分：搭街景、摆车辆，把诊断画到路面上，并写出一行原因。
use bevy::{camera::visibility::NoFrustumCulling, light::NotShadowCaster, prelude::*};
use laneflow_bevy::{LaneFlowFixed, LaneFlowFixedSet, LaneFlowSession};
use laneflow_runtime::VehicleStatus;

use super::{
    junction_cli::CameraPreset,
    junction_debug_scene::LANE_WIDTH,
    junction_host::{self as host, Fleet, OnRoad, Overlay, Present},
    junction_marks::Marks,
    options::CaptureRequest,
    orbit::{Orbit, Shot},
    stage::{
        self,
        caption::Caption,
        capture,
        cars::Garage,
        look::{Palette, Tint},
        pin::{self, Pin},
        scenery,
    },
    street::{Street, surface::Surface},
};

const HINTS: &str = "F2 why the car stops    Tab next car    1 junction    2 network    N light or dark    drag to pan, right-drag to turn, scroll to zoom";

#[derive(Resource)]
struct Shots {
    junction: Shot,
    network: Shot,
}

/// 画在路面上的一层标记，每帧重做。
#[derive(Component)]
struct Layer {
    is_accent: bool,
}

pub(super) fn install(app: &mut App, street: Street, preset: CameraPreset) -> Result<(), String> {
    let junction = street.main_junction().ok_or("路网没有信号路口")?;
    let shots = Shots {
        junction: Shot::near(junction.centre),
        network: Shot::over(street.low, street.high),
    };
    let mut orbit = Orbit::new(
        match preset {
            CameraPreset::Junction | CameraPreset::Car => shots.junction,
            CameraPreset::Network => shots.network,
        },
        street.low,
        street.high,
    );
    if preset == CameraPreset::Car {
        // 一开始就对准车。出图停在第 0 拍时时间不走，镜头飞不过去。
        let car = selected(app.world()).ok_or("路上没有可以跟的车")?;
        orbit.follow(car.translation, *car.forward());
        orbit.arrive();
    }
    stage::install(app, street, orbit, HINTS);
    app.insert_resource(shots)
        .add_systems(Startup, setup.after(stage::Built))
        .add_systems(Update, (choose, fly).chain().before(stage::Framed))
        .add_systems(
            LaneFlowFixed,
            log.in_set(LaneFlowFixedSet::Observe).after(host::observe),
        )
        .configure_sets(PostUpdate, stage::Placed.after(Present))
        .add_systems(
            PostUpdate,
            (
                (show_cars, show_marks, show_pins).in_set(stage::Placed),
                write_caption.after(Present).in_set(stage::Captioned),
            ),
        );
    Ok(())
}

/// 正在诊断的车的位姿。
fn selected(world: &World) -> Option<&Transform> {
    let vehicle = world.resource::<Overlay>().selection.vehicle()?;
    let session = world.resource::<LaneFlowSession>();
    world.get(session.vehicle_entity(vehicle)?)
}

pub(super) fn install_capture(app: &mut App, request: CaptureRequest) {
    capture::install(app, request, |world| {
        let text = caption(
            world.resource::<LaneFlowSession>(),
            world.resource::<Fleet>(),
            world.resource::<Overlay>(),
        );
        let mut shown = world.query_filtered::<&Text, With<Caption>>();
        if !shown.single(world).is_ok_and(|shown| shown.0 == text) {
            return Err("屏幕文字与同帧诊断不符".into());
        }
        Ok(format!("caption={text:?}"))
    });
}

fn setup(
    mut commands: Commands,
    fleet: Res<Fleet>,
    mut palette: ResMut<Palette>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) -> Result {
    let garage = Garage::new(
        fleet.vehicle_length,
        &mut meshes,
        &mut materials,
        &mut palette,
    )?;
    for (slot, &entity) in fleet.entities.iter().enumerate() {
        commands.entity(entity).insert(Visibility::Hidden);
        garage.dress(&mut commands, entity, slot);
    }
    commands.insert_resource(garage);
    for (tint, is_accent) in [(Tint::Ink, false), (Tint::Accent, true)] {
        commands.spawn((
            Layer { is_accent },
            Mesh3d(meshes.add(scenery::mesh(&Surface::default()))),
            MeshMaterial3d(palette.flat(tint, &mut materials)),
            NotShadowCaster,
            // 网格每帧在变，不按旧的范围剔除。
            NoFrustumCulling,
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

fn choose(
    keys: Res<ButtonInput<KeyCode>>,
    session: Res<LaneFlowSession>,
    mut overlay: ResMut<Overlay>,
) {
    if keys.just_pressed(KeyCode::F2) {
        overlay.is_on = !overlay.is_on;
        overlay.selection = default();
        overlay.refresh(&session);
    }
    if keys.just_pressed(KeyCode::Tab) {
        overlay.is_on = true;
        overlay.selection.next(&session);
        overlay.refresh(&session);
    }
}

/// 打开诊断或换车时飞过去跟着；之后镜头被移开就不再跟，直到再次选车。
fn fly(
    keys: Res<ButtonInput<KeyCode>>,
    session: Res<LaneFlowSession>,
    overlay: Res<Overlay>,
    shots: Res<Shots>,
    vehicles: Query<&Transform, With<OnRoad>>,
    mut cameras: Query<&mut Orbit>,
) -> Result {
    let mut orbit = cameras.single_mut()?;
    let car = overlay.selection.vehicle();
    let car = car.and_then(|car| session.vehicle_entity(car));
    if overlay.is_on
        && let Some(car) = car
    {
        let car = vehicles.get(car)?;
        let (at, ahead) = (car.translation, *car.forward());
        if keys.any_just_pressed([KeyCode::F2, KeyCode::Tab]) {
            orbit.follow(at, ahead);
        }
        orbit.track(at, ahead);
    }
    if keys.just_pressed(KeyCode::Digit1) {
        orbit.fly_to(shots.junction);
    } else if keys.just_pressed(KeyCode::Digit2) {
        orbit.fly_to(shots.network);
    }
    Ok(())
}

fn show_cars(mut vehicles: Query<(&OnRoad, &mut Visibility)>) {
    for (on_road, mut visibility) in &mut vehicles {
        visibility.set_if_neq(shown(on_road.0));
    }
}

fn show_marks(
    session: Res<LaneFlowSession>,
    overlay: Res<Overlay>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut layers: Query<(&Layer, &Mesh3d, &mut Visibility)>,
) -> Result {
    let marks = overlay.diagnosis.as_ref().and_then(|diagnosis| {
        let revision = session.world().revision();
        Marks::draw(&revision, diagnosis, LANE_WIDTH)
    });
    let marks = marks.unwrap_or_default();
    for (layer, shape, mut visibility) in &mut layers {
        let surface = if layer.is_accent {
            &marks.accent
        } else {
            &marks.ink
        };
        let has_marks = !surface.positions.is_empty();
        visibility.set_if_neq(shown(has_marks));
        if has_marks {
            meshes.insert(&shape.0, scenery::mesh(surface))?;
        }
    }
    Ok(())
}

/// 诊断的车，和占着冲突区的那辆车。
fn show_pins(
    session: Res<LaneFlowSession>,
    fleet: Res<Fleet>,
    overlay: Res<Overlay>,
    vehicles: Query<&Transform, (With<OnRoad>, Without<Pin>)>,
    mut pins: Query<(&Pin, &mut Transform, &mut Visibility)>,
) {
    for (pin, mut place, mut visibility) in &mut pins {
        let vehicle = overlay.diagnosis.as_ref().and_then(|diagnosis| {
            let vehicle = if pin.is_accent {
                diagnosis.vehicle
            } else {
                diagnosis.holder?
            };
            vehicles.get(session.vehicle_entity(vehicle)?).ok()
        });
        visibility.set_if_neq(shown(vehicle.is_some()));
        if let Some(vehicle) = vehicle {
            *place = pin::above(vehicle, fleet.vehicle_length);
        }
    }
}

fn shown(is_shown: bool) -> Visibility {
    if is_shown {
        Visibility::Inherited
    } else {
        Visibility::Hidden
    }
}

fn caption(session: &LaneFlowSession, fleet: &Fleet, overlay: &Overlay) -> String {
    if overlay.is_on {
        let diagnosis = overlay.diagnosis.as_ref();
        return diagnosis.map_or_else(|| "No car on the road".into(), |one| one.headline.clone());
    }
    let states = fleet.vehicles.iter();
    let states = states.filter_map(|spawned| session.world().vehicle(spawned.vehicle));
    let active = states.filter(|state| state.status() == VehicleStatus::Active);
    let (mut driving, mut stopped) = (0, 0);
    for state in active {
        if state.speed_mm_s() == 0 {
            stopped += 1;
        } else {
            driving += 1;
        }
    }
    format!("{driving} driving    {stopped} stopped")
}

fn write_caption(
    session: Res<LaneFlowSession>,
    fleet: Res<Fleet>,
    overlay: Res<Overlay>,
    mut text: Query<&mut Text, With<Caption>>,
) {
    for mut text in &mut text {
        text.set_if_neq(Text(caption(&session, &fleet, &overlay)));
    }
}

/// 观测有变化时把完整内容写进日志。
fn log(
    session: Res<LaneFlowSession>,
    fleet: Res<Fleet>,
    overlay: Res<Overlay>,
    mut last: Local<String>,
) {
    let Some(diagnosis) = &overlay.diagnosis else {
        return;
    };
    if *last == diagnosis.detail {
        return;
    }
    last.clone_from(&diagnosis.detail);
    let mut vehicles = fleet.vehicles.iter();
    let role = vehicles.find(|one| one.vehicle == diagnosis.vehicle);
    println!(
        "tick={} role={} {} | {}",
        session.world().tick_index(),
        role.map_or("-", |one| one.role.tag()),
        diagnosis.detail,
        diagnosis.headline
    );
}

#[cfg(test)]
mod tests {
    use super::super::{junction_debug_scene as scene, junction_host};
    use super::*;

    #[test]
    fn cars_marks_and_pins_are_in_place_before_the_frame_is_drawn() {
        let install = |app: &mut App| {
            let scene = scene::build().unwrap();
            let revision = scene.session.world().revision();
            let street = Street::read(&revision, LANE_WIDTH).unwrap();
            junction_host::install(app, scene, true).unwrap();
            super::install(app, street, CameraPreset::Car).unwrap();
        };
        stage::assert_placed(install, show_cars);
        stage::assert_placed(install, show_marks);
        stage::assert_placed(install, show_pins);
        stage::assert_placed(install, stage::lamps::show);
    }

    /// 第 0 拍出图时时间一直不走，镜头也要对着正在诊断的车。用真正的镜头系统，只是不开窗口。
    #[test]
    fn the_camera_starts_behind_the_car_without_any_time_passing() {
        use bevy::{
            log::LogPlugin,
            render::{RenderPlugin, settings::WgpuSettings},
            time::TimeUpdateStrategy,
            winit::WinitPlugin,
        };
        let scene = scene::build().unwrap();
        let revision = scene.session.world().revision();
        let street = Street::read(&revision, LANE_WIDTH).unwrap();
        let settings = WgpuSettings {
            backends: None,
            ..default()
        };
        let plugins = DefaultPlugins.set(RenderPlugin {
            render_creation: settings.into(),
            ..default()
        });
        let mut app = App::new();
        app.add_plugins(plugins.disable::<WinitPlugin>().disable::<LogPlugin>())
            .insert_resource(TimeUpdateStrategy::ManualDuration(default()));
        junction_host::install(&mut app, scene, true).unwrap();
        super::install(&mut app, street, CameraPreset::Car).unwrap();
        app.finish();
        app.cleanup();
        for _ in 0..3 {
            app.update();
            let session = app.world().resource::<LaneFlowSession>();
            assert_eq!(session.world().tick_index(), 0);
            let car = *selected(app.world()).unwrap();
            let mut cameras = app
                .world_mut()
                .query_filtered::<&Transform, With<Camera3d>>();
            let camera = cameras.single(app.world()).unwrap();
            // 视线穿过车头，大致顺着车的方向。
            let sight = (car.translation - camera.translation).normalize();
            assert!(sight.dot(*camera.forward()) > 0.999_9);
            let planar = |way: Dir3| way.xz().normalize();
            assert!(planar(camera.forward()).dot(planar(car.forward())) > 0.9);
        }
    }
}
