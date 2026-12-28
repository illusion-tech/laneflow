//! 在指定 Tick 出图：先等渲染管线就绪，再按固定步长推进，停在目标 Tick 上拍下画面。
use std::{error::Error, path::PathBuf, time::Duration};

use bevy::{
    prelude::*,
    render::view::screenshot::{Screenshot, ScreenshotCaptured},
    time::{TimeSystems, TimeUpdateStrategy},
};
use laneflow_bevy::LaneFlowSession;

use super::{super::options::CaptureRequest, Captioned};

const WARMUP_FRAMES: u64 = 150;
const STEP_DELTA: Duration = Duration::from_millis(64);
const TICK: Duration = Duration::from_millis(16);

/// 拍摄前由示例核对画面与数据，并给出写进日志的一行说明；核对不通过就不存图。
type Check = fn(&mut World) -> Result<String, String>;

#[derive(Resource)]
struct Capture {
    request: CaptureRequest,
    check: Check,
    frame: u64,
    is_done: bool,
}

pub(crate) fn install(app: &mut App, request: CaptureRequest, check: Check) {
    app.insert_resource(Capture {
        request,
        check,
        frame: 0,
        is_done: false,
    })
    .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::ZERO))
    .add_systems(First, advance.before(TimeSystems))
    .add_systems(PostUpdate, capture.after(Captioned));
}

fn advance(
    mut capture: ResMut<Capture>,
    session: Res<LaneFlowSession>,
    mut strategy: ResMut<TimeUpdateStrategy>,
) {
    capture.frame += 1;
    let left = capture
        .request
        .tick
        .saturating_sub(session.world().tick_index());
    let delta = if capture.frame <= WARMUP_FRAMES {
        Duration::ZERO
    } else {
        STEP_DELTA.min(TICK * u32::try_from(left).unwrap_or(u32::MAX))
    };
    *strategy = TimeUpdateStrategy::ManualDuration(delta);
}

fn capture(world: &mut World) {
    let capture = world.resource::<Capture>();
    let session = world.resource::<LaneFlowSession>();
    let report = session.frame_report();
    if capture.is_done
        || capture.frame <= WARMUP_FRAMES
        || session.world().tick_index() != capture.request.tick
        || report.steps_run() != 0
        || !report.backlog().is_zero()
    {
        return;
    }
    let note = (capture.check)(world);
    let mut capture = world.resource_mut::<Capture>();
    capture.is_done = true;
    let note = match note {
        Ok(note) => note,
        Err(error) => {
            eprintln!("出图失败：{error}");
            world.write_message(AppExit::error());
            return;
        }
    };
    let capture = world.resource::<Capture>();
    let (tick, path) = (capture.request.tick, capture.request.path.clone());
    println!("capture tick={tick} {note} path={}", path.display());
    shoot(world, path, || Ok(()));
}

/// 拍下当前画面并退出；`also` 在图片存好之后运行。任一步失败都以非零状态退出。
pub(crate) fn shoot(
    world: &mut World,
    path: PathBuf,
    also: impl Fn() -> Result<(), Box<dyn Error>> + Send + Sync + 'static,
) {
    world.spawn(Screenshot::primary_window()).observe(
        move |captured: On<ScreenshotCaptured>, mut exit: MessageWriter<AppExit>| {
            let saved = (|| -> Result<(), Box<dyn Error>> {
                let image = captured
                    .image
                    .clone()
                    .try_into_dynamic()
                    .map_err(|error| format!("{error:?}"))?;
                image.to_rgb8().save(&path)?;
                also()
            })();
            exit.write(match saved {
                Ok(()) => {
                    println!("screenshot saved: {}", path.display());
                    AppExit::Success
                }
                Err(error) => {
                    eprintln!("出图失败：{error}");
                    AppExit::error()
                }
            });
        },
    );
}
