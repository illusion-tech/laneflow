//! 窗口部分：街景、镜头、信号灯和车的模型。接进自己的项目时，这些换成你自己的画面。
#[path = "options.rs"]
mod options;
#[path = "orbit.rs"]
mod orbit;
#[path = "random.rs"]
#[allow(dead_code)]
mod random;
#[path = "stage/mod.rs"]
mod stage;
#[path = "street/mod.rs"]
mod street;
#[path = "vehicle_body.rs"]
mod vehicle_body;
#[path = "vehicle_models.rs"]
mod vehicle_models;

use bevy::prelude::*;
use laneflow_bevy::LaneFlowSession;

use super::authoring::{LANE_WIDTH, VEHICLE_LENGTH};
use orbit::{Orbit, Shot};
use stage::{
    caption::Caption,
    capture::{self, Reading},
    cars::Garage,
    look::Palette,
    pin::{self, Pin},
};
use street::{Setting, Street};

const NAME: &str = "quickstart";
const HINTS: &str = "1 junction    2 both blocks    3 follow a car    N light or dark    drag to pan, right-drag to turn, scroll to zoom";
const DEFAULT_CAPTURE_TICK: u64 = 300;
/// 街区外侧的地面多铺这么宽；楼不高，挡不住镜头。
const MARGIN: f32 = 24.0;
const TALLEST: f32 = 9.0;

#[derive(Resource)]
struct Shots {
    junction: Shot,
    whole: Shot,
}

/// 按命令行打开窗口，搭好街景；只看帮助时返回 `None`。
#[cfg_attr(test, allow(dead_code))]
pub fn open(session: &LaneFlowSession) -> Result<Option<App>, String> {
    let options = options::from_command_line(NAME, HINTS, DEFAULT_CAPTURE_TICK)?;
    let Some(options) = options else {
        return Ok(None);
    };
    let mut app = stage::window(NAME, &options);
    furnish(&mut app, session)?;
    if let Some(request) = options.capture {
        capture::install(&mut app, request, read);
    }
    Ok(Some(app))
}

/// 街景、镜头、车的模型和屏幕文字。
fn furnish(app: &mut App, session: &LaneFlowSession) -> Result<(), String> {
    let setting = Setting {
        margin: MARGIN,
        tallest: TALLEST,
        ..Setting::default()
    };
    let street = Street::read_with(&session.world().revision(), LANE_WIDTH, &setting)?;
    let shots = Shots {
        junction: Shot {
            distance: 190.0,
            ..Shot::near(Vec3::ZERO)
        },
        whole: Shot::whole(street.low + MARGIN, street.high - MARGIN, 0.5),
    };
    let orbit = Orbit::new(shots.junction, street.low, street.high);
    stage::install(app, street, orbit, HINTS);
    app.insert_resource(shots)
        .add_systems(Startup, dress.after(stage::Built))
        .add_systems(Update, fly.before(stage::Framed))
        .configure_sets(PostUpdate, stage::Placed.after(super::sync))
        .add_systems(
            PostUpdate,
            (
                track.in_set(stage::Placed),
                write_caption.after(super::sync).in_set(stage::Captioned),
            ),
        );
    Ok(())
}

/// 出图时屏幕上应当写着什么。位姿没有写成的那一帧，车还在原处，不出图。
fn read(world: &World) -> Result<Reading, String> {
    if let Some(error) = &world.resource::<super::Poses>().error {
        return Err(error.clone());
    }
    let text = count(world.resource());
    let note = text.clone();
    Ok(Reading { text, note })
}

/// 给每辆车的实体挂上模型。
fn dress(
    mut commands: Commands,
    session: Res<LaneFlowSession>,
    mut palette: ResMut<Palette>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) -> Result {
    let garage = Garage::new(VEHICLE_LENGTH, &mut meshes, &mut materials, &mut palette)?;
    for (slot, (vehicle, _)) in session.world().committed_pose_sources().enumerate() {
        let entity = session.vehicle_entity(vehicle).ok_or("车辆没有绑定实体")?;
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

/// 被跟随的车：第一辆。
fn followed(session: &LaneFlowSession) -> Option<Entity> {
    let (vehicle, _) = session.world().committed_pose_sources().next()?;
    session.vehicle_entity(vehicle)
}

fn fly(
    keys: Res<ButtonInput<KeyCode>>,
    shots: Res<Shots>,
    session: Res<LaneFlowSession>,
    cars: Query<&Transform, Without<Orbit>>,
    mut cameras: Query<&mut Orbit>,
) -> Result {
    let mut orbit = cameras.single_mut()?;
    if keys.just_pressed(KeyCode::Digit1) {
        orbit.fly_to(shots.junction);
    } else if keys.just_pressed(KeyCode::Digit2) {
        orbit.fly_to(shots.whole);
    } else if keys.just_pressed(KeyCode::Digit3)
        && let Some(car) = followed(&session)
    {
        let car = cars.get(car)?;
        orbit.follow(car.translation, *car.forward());
    }
    Ok(())
}

fn track(
    session: Res<LaneFlowSession>,
    cars: Query<&Transform, Without<Pin>>,
    mut cameras: Query<&mut Orbit>,
    mut pins: Query<(&mut Transform, &mut Visibility), With<Pin>>,
) -> Result {
    let Some(car) = followed(&session) else {
        return Ok(());
    };
    let car = cars.get(car)?;
    cameras.single_mut()?.track(car.translation, *car.forward());
    let (mut place, mut is_shown) = pins.single_mut()?;
    *place = pin::above(car, VEHICLE_LENGTH);
    is_shown.set_if_neq(Visibility::Inherited);
    Ok(())
}

fn count(session: &LaneFlowSession) -> String {
    let world = session.world();
    let cars = world.committed_pose_sources();
    let (mut moving, mut stopped) = (0, 0);
    for state in cars.filter_map(|(vehicle, _)| world.vehicle(vehicle)) {
        if state.speed_mm_s() > 0 {
            moving += 1;
        } else {
            stopped += 1;
        }
    }
    format!("{moving} driving    {stopped} stopped")
}

fn write_caption(session: Res<LaneFlowSession>, mut text: Query<&mut Text, With<Caption>>) {
    for mut text in &mut text {
        text.set_if_neq(Text(count(&session)));
    }
}

#[cfg(test)]
mod tests {
    use super::{stage::testing, *};

    fn install(app: &mut App) {
        let session = super::super::session().unwrap();
        furnish(app, &session).unwrap();
        super::super::install(app, session).unwrap();
    }

    #[test]
    fn the_lamps_and_the_pin_are_in_place_before_the_frame_is_drawn() {
        testing::assert_placed(install, track);
        testing::assert_placed(install, stage::lamps::show);
    }

    #[test]
    fn cars_are_drawn_larger_from_afar() {
        assert!(testing::scale_from_afar(install) > 1.2);
    }

    #[test]
    fn the_first_frame_shows_its_own_numbers() {
        testing::assert_captioned(install, |world| read(world).unwrap().text);
    }
}
