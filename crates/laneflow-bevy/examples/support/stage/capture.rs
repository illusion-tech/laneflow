//! 在指定 Tick 出图：先等渲染管线就绪，再按固定步长推进，停在目标 Tick 上拍下画面。
use std::{error::Error, path::PathBuf, time::Duration};

use bevy::{
    prelude::*,
    render::view::screenshot::{Screenshot, ScreenshotCaptured},
    time::{TimeSystems, TimeUpdateStrategy},
};
use laneflow_bevy::LaneFlowSession;

use super::{super::options::CaptureRequest, Captioned, caption};

const WARMUP_FRAMES: u64 = 150;
const STEP_DELTA: Duration = Duration::from_millis(64);
const TICK: Duration = Duration::from_millis(16);

/// 示例从这一帧的数据算出：左上角应当写着什么，和写进日志的一行说明。
pub(crate) struct Reading {
    pub text: String,
    pub note: String,
}

type Read = fn(&World) -> Result<Reading, String>;

#[derive(Resource)]
struct Capture {
    request: CaptureRequest,
    read: Read,
    frame: u64,
    is_done: bool,
}

pub(crate) fn install(app: &mut App, request: CaptureRequest, read: Read) {
    app.insert_resource(Capture {
        request,
        read,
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
    let (tick, path) = (capture.request.tick, capture.request.path.clone());
    let reading = (capture.read)(world);
    world.resource_mut::<Capture>().is_done = true;
    let taken = reading.and_then(|Reading { text, note }| {
        shoot(world, path.clone(), &text, || Ok(()))?;
        println!("capture tick={tick} {note} path={}", path.display());
        Ok(())
    });
    if let Err(error) = taken {
        give_up(world, &error);
    }
}

/// 不存图，以非零状态退出。
pub(crate) fn give_up(world: &mut World, error: &str) {
    eprintln!("出图失败：{error}");
    world.write_message(AppExit::error());
}

/// 左上角写的正是 `text` 才拍下当前画面，存好后退出；`also` 在图片存好之后运行。
/// 开拍之后任一步失败，都以非零状态退出。
pub(crate) fn shoot(
    world: &mut World,
    path: PathBuf,
    text: &str,
    also: impl Fn() -> Result<(), Box<dyn Error>> + Send + Sync + 'static,
) -> Result<(), String> {
    caption::verify(world, text)?;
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
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 屏幕上有 `shown` 这几行字，要拍的画面应当写着 `2 cars`。返回拍没拍，和退出状态。
    fn take(shown: &[&str]) -> (bool, Option<AppExit>) {
        let mut world = World::new();
        world.init_resource::<Messages<AppExit>>();
        for text in shown {
            world.spawn((Text::new(*text), caption::Caption));
        }
        // 按键提示也是文字，不参与核对。
        world.spawn(Text::new("N light or dark"));
        if let Err(error) = shoot(&mut world, "a.png".into(), "2 cars", || Ok(())) {
            give_up(&mut world, &error);
        }
        let mut shots = world.query::<&Screenshot>();
        let is_taken = shots.iter(&world).next().is_some();
        let mut exits = world.resource_mut::<Messages<AppExit>>();
        (is_taken, exits.drain().next())
    }

    #[test]
    fn a_picture_is_taken_only_when_the_screen_says_what_the_data_says() {
        assert_eq!(take(&["2 cars"]), (true, None));
        let refused = (false, Some(AppExit::error()));
        for shown in [&[][..], &[""], &["1 car"], &["2 cars", "2 cars"]] {
            assert_eq!(take(shown), refused, "{shown:?}");
        }
    }
}
