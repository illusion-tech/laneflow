//! 窗口部分：搭街景、摆车辆，镜头跟着其中一辆。
use bevy::prelude::*;
use laneflow_bevy::LaneFlowSession;
use laneflow_runtime::VehicleStatus;

use super::{
    corridor_cli::CameraPreset,
    corridor_host::{Population, Present, Proxies, Summary},
    orbit::{Orbit, Shot},
    stage::{
        self,
        caption::Caption,
        cars::Garage,
        look::Palette,
        pin::{self, Pin},
    },
    street::Street,
};

const HINTS: &str = "1 follow a car    2 whole corridor    N light or dark    drag to pan, right-drag to turn, scroll to zoom";
/// 每隔多少拍写一行日志，约 10 秒。
const TICKS_PER_LOG: u64 = 625;

#[derive(Resource)]
struct Shots {
    corridor: Shot,
    /// 被跟随的槽位；回流后换了车，实体不变。
    slot: usize,
}

pub(super) fn install(app: &mut App, street: Street, preset: CameraPreset) -> Result<(), String> {
    let middle = (street.low + street.high) * 0.5;
    let proxies = app.world().resource::<Proxies>();
    let places = proxies.entities.iter().enumerate();
    let places = places
        .filter_map(|(slot, &entity)| Some((slot, app.world().get::<Transform>(entity)?)))
        .map(|(slot, place)| (slot, *place));
    let away = |car: &Transform| car.translation.xz().distance(middle);
    let (slot, car) = places
        .min_by(|(_, a), (_, b)| away(a).total_cmp(&away(b)))
        .ok_or("走廊里没有车")?;
    let shots = Shots {
        corridor: Shot::over(street.low, street.high),
        slot,
    };
    let mut orbit = Orbit::new(shots.corridor, street.low, street.high);
    if preset == CameraPreset::Car {
        orbit.follow(car.translation, *car.forward());
        orbit.arrive();
    }
    stage::install(app, street, orbit, HINTS);
    app.insert_resource(shots)
        .add_systems(Startup, setup.after(stage::Built))
        .add_systems(Update, fly.before(stage::Framed))
        .configure_sets(PostUpdate, stage::Placed.after(Present))
        .add_systems(
            PostUpdate,
            (
                // 标记随车一起显示和隐藏。
                (show_cars, track).chain().in_set(stage::Placed),
                (write_caption.in_set(stage::Captioned), log).after(Present),
            ),
        );
    Ok(())
}

fn setup(
    mut commands: Commands,
    proxies: Res<Proxies>,
    mut palette: ResMut<Palette>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) -> Result {
    let garage = Garage::new(
        proxies.vehicle_length,
        &mut meshes,
        &mut materials,
        &mut palette,
    )?;
    commands.entity(proxies.root).insert(Visibility::default());
    for (slot, &entity) in proxies.entities.iter().enumerate() {
        commands.entity(entity).insert(Visibility::default());
        garage.dress(&mut commands, entity, slot);
    }
    commands.insert_resource(garage);
    pin::spawn(
        &mut commands,
        &mut meshes,
        &mut materials,
        &mut palette,
        true,
    );
    Ok(())
}

fn fly(
    keys: Res<ButtonInput<KeyCode>>,
    shots: Res<Shots>,
    proxies: Res<Proxies>,
    vehicles: Query<&Transform, Without<Orbit>>,
    mut cameras: Query<&mut Orbit>,
) -> Result {
    let mut orbit = cameras.single_mut()?;
    if keys.just_pressed(KeyCode::Digit1) {
        let car = vehicles.get(proxies.entities[shots.slot])?;
        orbit.follow(car.translation, *car.forward());
    } else if keys.just_pressed(KeyCode::Digit2) {
        orbit.fly_to(shots.corridor);
    }
    Ok(())
}

/// 等待回流的车已经离开道路：保留位姿，但不画出来。
fn show_cars(
    session: Res<LaneFlowSession>,
    population: Res<Population>,
    proxies: Res<Proxies>,
    mut vehicles: Query<&mut Visibility>,
) {
    for (slot, &entity) in proxies.entities.iter().enumerate() {
        let vehicle = population.0.logical_vehicle(slot);
        let state = vehicle.and_then(|vehicle| session.world().vehicle(vehicle));
        let is_gone = state.is_none_or(|state| state.status() == VehicleStatus::Completed);
        if let Ok(mut visibility) = vehicles.get_mut(entity) {
            visibility.set_if_neq(if is_gone {
                Visibility::Hidden
            } else {
                Visibility::Inherited
            });
        }
    }
}

/// 镜头和标记跟着被选的车。
fn track(
    shots: Res<Shots>,
    proxies: Res<Proxies>,
    vehicles: Query<(&Transform, &Visibility), Without<Pin>>,
    mut cameras: Query<&mut Orbit>,
    mut pins: Query<(&mut Transform, &mut Visibility), With<Pin>>,
) -> Result {
    let (vehicle, &visibility) = vehicles.get(proxies.entities[shots.slot])?;
    cameras
        .single_mut()?
        .track(vehicle.translation, *vehicle.forward());
    let (mut place, mut is_shown) = pins.single_mut()?;
    *place = pin::above(vehicle, proxies.vehicle_length);
    is_shown.set_if_neq(visibility);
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

fn log(summary: Res<Summary>, mut last: Local<u64>) {
    let Some(summary) = &summary.current else {
        return;
    };
    if summary.tick / TICKS_PER_LOG != *last {
        *last = summary.tick / TICKS_PER_LOG;
        println!("{}", summary.log());
    }
}

#[cfg(test)]
mod tests {
    use laneflow_scenario::signalized_corridor::CorridorPopulationConfig;

    use super::super::{corridor_host, corridor_scene};
    use super::*;

    fn install(app: &mut App) {
        let config = CorridorPopulationConfig::try_new(100, 0).unwrap();
        let scene = corridor_scene::build(config).unwrap();
        let street = corridor_scene::street(&scene.session.world().revision()).unwrap();
        corridor_host::install(app, scene).unwrap();
        super::install(app, street, CameraPreset::Car).unwrap();
    }

    #[test]
    fn cars_and_the_pin_are_in_place_before_the_frame_is_drawn() {
        stage::testing::assert_placed(install, show_cars);
        stage::testing::assert_placed(install, track);
    }

    /// 拐角只够原尺寸的车驶过。
    #[test]
    fn cars_keep_their_size_from_afar() {
        assert_eq!(stage::testing::scale_from_afar(install), 1.0);
    }
}
