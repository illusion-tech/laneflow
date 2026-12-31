//! 车道、设施带和护栏的边界从哪里读：横断面随路网一起发布，宿主给出沿路的位置，取回每条带的左右两边。
//!
//! 画面里的路完全按取回的数据画。橙色剖线可以沿路移动，在每条边界上立一根标杆。
#[path = "support/cross_section_geometry.rs"]
mod geometry;
#[path = "support/options.rs"]
mod options;
#[path = "support/orbit.rs"]
mod orbit;
#[path = "support/random.rs"]
#[allow(dead_code)]
mod random;
#[path = "support/cross_section_road.rs"]
mod road;
#[path = "support/cross_section_scene.rs"]
mod scene;
#[path = "support/stage/mod.rs"]
mod stage;
#[path = "support/street/mod.rs"]
mod street;
#[path = "support/vehicle_body.rs"]
#[allow(dead_code)]
mod vehicle_body;
#[path = "support/vehicle_models.rs"]
#[allow(dead_code)]
mod vehicle_models;

use std::{error::Error, path::PathBuf, sync::Arc};

use bevy::{light::NotShadowCaster, prelude::*};
use laneflow_bevy::{LaneFlowRoadSurface, RoadStrip};
use laneflow_static_contract::{EntityKind, RoadCorridorOrdinal};
use laneflow_static_network::{FacilityKind, SharedNetworkRevision};

use geometry::DisplayGeometry;
use options::Reader;
use orbit::{Orbit, Shot};
use stage::{caption::Caption, capture, look::Tint, scenery::Props};
use street::surface;

const NAME: &str = "road_cross_section";
const HINTS: &str = "left / right move the cut    1 whole road    2 close up    N light or dark    drag to pan, right-drag to turn, scroll to zoom";
/// 底板比路多铺这么宽，比路面最低处低这么多（米）。
const MARGIN: f32 = 10.0;
const DROP: f32 = 0.03;
/// 按住方向键时剖线每秒移动的距离（米）。
const SPEED: f64 = 14.0;
/// 出图前等渲染管线就绪的帧数。
const WARMUP_FRAMES: u32 = 150;

/// 正在看的一条走廊。
#[derive(Resource)]
struct Road {
    root: Arc<SharedNetworkRevision>,
    corridor: u32,
    frame: u32,
}

impl Road {
    fn surface(&self) -> Result<LaneFlowRoadSurface<'_>, Box<dyn Error>> {
        scene::bind(&self.root, self.corridor, self.frame)
    }
}

#[derive(Resource)]
struct Drawing(DisplayGeometry);

#[derive(Resource)]
struct Shots {
    whole: Shot,
    low: Vec2,
    high: Vec2,
    level: f32,
}

/// 剖线在路上的位置和路的全长（米）。
#[derive(Resource)]
struct Cut {
    at: f64,
    length: f64,
}

#[derive(Component)]
struct CutLine;

fn main() -> Result<AppExit, Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let mut common = Reader::default();
    let (mut network, mut corridor, mut frame) = (None, None, None);
    while let Some(flag) = args.next() {
        let number = |value| -> Result<u32, String> {
            let number = options::number(&flag, value)?;
            u32::try_from(number).map_err(|_| format!("{flag} 溢出"))
        };
        match flag.as_str() {
            "--help" => {
                println!(
                    "LaneFlow {NAME}
  --network FILE     compiled road network (.lfca) with road cross sections (default: built in)
  --corridor N       road corridor to show (default: the first with a cross section)
  --frame N          canonical frame (default: that of the corridor)
  --look LOOK        light | dark (default: light)
  --screenshot PATH  save a .png and exit
  --record DIR       save numbered frames for a recording, see site/README.md
Mouse: wheel zoom; left drag pan; right drag orbit
{HINTS}"
                );
                return Ok(AppExit::Success);
            }
            "--network" if network.is_none() => {
                network = Some(PathBuf::from(args.next().ok_or("--network 缺少值")?));
            }
            "--corridor" if corridor.is_none() => corridor = Some(number(args.next())?),
            "--frame" if frame.is_none() => frame = Some(number(args.next())?),
            "--look" | "--screenshot" | "--record" | "--ticks" => common.read(&flag, &mut args)?,
            _ => return Err(format!("未知或重复参数：{flag}").into()),
        }
    }
    let options = common.finish(0)?;

    let root = match network {
        Some(path) => scene::from_lfca(&std::fs::read(path)?)?,
        None => road::revision()?,
    };
    let road = find(root, corridor, frame)?;
    let surface = road.surface()?;
    describe(&road, &surface)?;
    let mut app = stage::window(NAME, &options);
    install(&mut app, road)?;
    if let Some(request) = options.capture {
        install_capture(&mut app, request.path);
    }
    Ok(app.run())
}

/// 按取回的横断面布景，摆好镜头和剖线。
fn install(app: &mut App, road: Road) -> Result<(), Box<dyn Error>> {
    let surface = road.surface()?;
    let drawing = geometry::build(&surface).ok_or("路面截面数据不完整")?;
    let ends = surface.spans().last().ok_or("走廊没有路面")?.stations_mm;
    let length = ends[1].0 as f64 / 1000.0;

    let points = drawing.strips.iter().flat_map(|(_, part)| &part.positions);
    let bounds = points.fold(None, |bounds: Option<[Vec3; 2]>, &at| {
        let [low, high] = bounds.unwrap_or([at, at]);
        Some([low.min(at), high.max(at)])
    });
    let [low, high] = bounds.ok_or("没有可绘制的路面")?;
    let (level, low, high) = (low.y - DROP, low.xz() - MARGIN, high.xz() + MARGIN);
    let mut whole = Shot::whole(low + MARGIN * 0.5, high - MARGIN * 0.5, 1.25);
    whole.focus.y = level;

    stage::prepare(app, Orbit::new(whole, low, high), HINTS);
    app.insert_resource(Cut {
        at: length * 0.5,
        length,
    })
    .insert_resource(Drawing(drawing))
    .insert_resource(Shots {
        whole,
        low,
        high,
        level,
    })
    .insert_resource(road)
    .add_systems(Startup, build.after(stage::Built))
    .add_systems(Update, (slide, fly, mark).chain().before(stage::Framed));
    Ok(())
}

/// 等渲染管线就绪，核对屏幕文字后存图。这里没有交通，不必等到哪一拍。
fn install_capture(app: &mut App, path: PathBuf) {
    let mut frames = 0;
    let shoot = move |world: &mut World| {
        frames += 1;
        if frames != WARMUP_FRAMES {
            return;
        }
        let text = widths(world.resource(), world.resource());
        let taken = text.and_then(|text| capture::shoot(world, path.clone(), &text, || Ok(())));
        if let Err(error) = taken {
            capture::give_up(world, &error);
        }
    };
    app.add_systems(PostUpdate, shoot.after(stage::Captioned));
}

/// 没有指定时，取第一条带完整横断面的走廊，和它自己的坐标框架。
fn find(
    root: Arc<SharedNetworkRevision>,
    corridor: Option<u32>,
    frame: Option<u32>,
) -> Result<Road, Box<dyn Error>> {
    let spans = |corridor| {
        let corridor = RoadCorridorOrdinal::from_raw(corridor);
        root.station_mapping().surface_spans(corridor).first()
    };
    let count = root.identity().entity_count(EntityKind::RoadCorridor);
    let corridor = corridor.or_else(|| (0..count).find(|&corridor| spans(corridor).is_some()));
    let corridor = corridor.ok_or("路网没有完整横断面")?;
    let own = spans(corridor).ok_or("走廊没有完整横断面")?.frame;
    let frame = frame.unwrap_or(own.index() as u32);
    Ok(Road {
        root,
        corridor,
        frame,
    })
}

fn kind(road: &Road, strip: RoadStrip) -> Option<FacilityKind> {
    let relations = road.root.traffic().relations();
    match strip {
        RoadStrip::Lane(lane) => relations.section_kind(relations.authoring_section(lane)?),
        RoadStrip::Facility(band) => relations.band_kind(band),
    }
}

/// 把横断面的全部内容写进日志：每条带的左右两边，和边界上有什么。
fn describe(road: &Road, surface: &LaneFlowRoadSurface<'_>) -> Result<(), Box<dyn Error>> {
    let end = surface.spans().last().ok_or("走廊没有路面")?.stations_mm[1].0;
    let relations = road.root.traffic().relations();
    for strip in surface.strips() {
        let kind = kind(road, strip).and_then(|kind| relations.facility_kind_token(kind));
        let sides = [0, end].map(|station| surface.offsets_m(strip, station));
        println!(
            "{strip:?} kind={} start={:?} end={:?}",
            kind.unwrap_or("?"),
            sides[0],
            sides[1]
        );
    }
    for boundary in surface.boundaries() {
        let (key, stations) = (boundary.local_key(), boundary.stations_mm);
        println!(
            "boundary {key} stations_mm={stations:?} {:?}",
            boundary.payload
        );
    }
    Ok(())
}

fn build(drawing: Res<Drawing>, road: Res<Road>, shots: Res<Shots>, mut props: Props) {
    let Drawing(drawing) = &*drawing;
    props.ground(shots.low, shots.high, shots.level);
    for (strip, part) in &drawing.strips {
        let tint = match kind(&road, *strip) {
            Some(FacilityKind::Sidewalk) => Tint::Walk,
            _ if matches!(strip, RoadStrip::Lane(_)) => Tint::Road,
            _ => Tint::Island,
        };
        props.put(tint, part);
    }
    props.put(Tint::Marking, &drawing.paint);
    props.put(Tint::Section, &drawing.kerbs);
    if let Some(mut rails) = props.put(Tint::FaintInk, &drawing.rails) {
        rails.remove::<NotShadowCaster>();
    }
}

fn slide(keys: Res<ButtonInput<KeyCode>>, time: Res<Time<Real>>, mut cut: ResMut<Cut>) {
    // 帧率低时，轻点一下的按下和松开可能落在同一帧里。
    let is_held = |key| f64::from(keys.pressed(key) || keys.just_pressed(key));
    let way = is_held(KeyCode::ArrowRight) - is_held(KeyCode::ArrowLeft);
    if way != 0.0 {
        cut.at = (cut.at + way * SPEED * time.delta_secs_f64()).clamp(0.0, cut.length);
    }
}

fn fly(
    keys: Res<ButtonInput<KeyCode>>,
    shots: Res<Shots>,
    road: Res<Road>,
    cut: Res<Cut>,
    mut cameras: Query<&mut Orbit>,
) -> Result {
    let mut orbit = cameras.single_mut()?;
    if keys.just_pressed(KeyCode::Digit1) {
        orbit.fly_to(shots.whole);
    } else if keys.just_pressed(KeyCode::Digit2) {
        let surface = road.surface().map_err(|error| error.to_string())?;
        let frame = surface.sample(station(&cut)).ok_or("剖线不在路上")?;
        let [x, y, z] = frame.center_m.map(|meters| meters as f32);
        orbit.fly_to(Shot {
            focus: Vec3::new(x, y, z),
            distance: 60.0,
            ..shots.whole
        });
    }
    Ok(())
}

fn station(cut: &Cut) -> u64 {
    (cut.at * 1000.0) as u64
}

/// 屏幕上的一行：剖线的位置，和这一处车道与设施带各自的总宽。
fn widths(road: &Road, cut: &Cut) -> Result<String, String> {
    let surface = road.surface().map_err(|error| error.to_string())?;
    let (mut lanes, mut others) = (0.0, 0.0);
    for strip in surface.strips() {
        let sides = surface.offsets_m(strip, station(cut));
        let [left, right] = sides.ok_or("剖线不在路上")?;
        match strip {
            RoadStrip::Lane(_) => lanes += left - right,
            RoadStrip::Facility(_) => others += left - right,
        }
    }
    Ok(format!(
        "at {:.0} m    lanes {lanes:.1} m    facilities {others:.1} m",
        cut.at
    ))
}

/// 剖线移动后重画，并写出这一处的宽度。
fn mark(
    cut: Res<Cut>,
    road: Res<Road>,
    old: Query<Entity, With<CutLine>>,
    mut captions: Query<&mut Text, With<Caption>>,
    mut commands: Commands,
    mut props: Props,
) -> Result {
    if !cut.is_changed() {
        return Ok(());
    }
    let surface = road.surface().map_err(|error| error.to_string())?;
    let line = geometry::cut(&surface, station(&cut)).ok_or("剖线不在路上")?;
    for old in &old {
        commands.entity(old).despawn();
    }
    if let Some(mut line) = props.put(Tint::Accent, &line) {
        line.insert(CutLine);
    }
    let text = widths(&road, &cut)?;
    for mut caption in &mut captions {
        caption.0.clone_from(&text);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::render::view::screenshot::Screenshot;

    fn install(app: &mut App) {
        let road = find(road::revision().unwrap(), None, None).unwrap();
        super::install(app, road).unwrap();
    }

    #[test]
    fn the_first_frame_shows_the_widths_at_the_cut() {
        stage::testing::assert_captioned(install, |world| {
            widths(world.resource(), world.resource()).unwrap()
        });
    }

    /// 剖线动了，文字没有跟上：不出图。
    #[test]
    fn a_picture_needs_the_widths_of_the_current_cut() {
        for is_stale in [false, true] {
            let mut app = stage::testing::app(|app| {
                install(app);
                install_capture(app, "a.png".into());
                let slip = |mut cut: ResMut<Cut>| cut.bypass_change_detection().at = 3.0;
                if is_stale {
                    app.add_systems(PostUpdate, slip.before(stage::Captioned));
                }
            });
            for _ in 0..WARMUP_FRAMES {
                app.update();
            }
            let mut shots = app.world_mut().query::<&Screenshot>();
            assert_eq!(shots.iter(app.world()).count(), usize::from(!is_stale));
            let exit = app.should_exit();
            assert_eq!(exit, is_stale.then(AppExit::error));
        }
    }
}
