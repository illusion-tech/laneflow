//! 逐帧存图供录屏使用：从起点到终点每两拍存一张，按给定的时刻替访客按键，画面上不留文字。
//! 按键落在存图的那一拍上，那一张就是按下之后的画面。
//!
//! 时间由这里给出，机器快慢不影响画面；合成视频的命令见 `site/README.md`。
use std::{fs, time::Duration};

use bevy::{
    input::InputSystems,
    prelude::*,
    render::view::screenshot::{Screenshot, ScreenshotCaptured},
    time::{TimeSystems, TimeUpdateStrategy},
    window::WindowResolution,
};

use super::super::options::{Key, RecordRequest, TICKS_PER_FRAME};

/// 等渲染管线就绪。
const WARMUP_FRAMES: u32 = 150;
const TICK: Duration = Duration::from_millis(16);
/// 到起点之前走得快一些，也不绘制。
const TICKS_PER_SKIP: u32 = 4;

#[derive(Resource)]
struct Record {
    request: RecordRequest,
    warmup: u32,
    /// 这一帧画的是哪一拍。没有交通的示例也这样数。
    tick: u64,
    taken: u32,
    saved: u32,
}

/// 1,600 × 1,000 的窗口按 1.2 倍绘制，网页上缩小显示后仍然清楚。
pub(super) fn resolution() -> WindowResolution {
    WindowResolution::new(1_920, 1_200).with_scale_factor_override(1.2)
}

pub(super) fn install(app: &mut App, request: RecordRequest) {
    app.insert_resource(Record {
        request,
        warmup: WARMUP_FRAMES,
        tick: 0,
        taken: 0,
        saved: 0,
    })
    .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::ZERO))
    .add_systems(PostStartup, prepare)
    .add_systems(First, advance.before(TimeSystems))
    .add_systems(PreUpdate, press.after(InputSystems))
    .add_systems(Last, take);
}

fn prepare(
    mut commands: Commands,
    record: Res<Record>,
    texts: Query<Entity, With<Text>>,
) -> Result {
    fs::create_dir_all(&record.request.directory)?;
    for text in &texts {
        commands.entity(text).despawn();
    }
    Ok(())
}

fn advance(
    mut record: ResMut<Record>,
    mut strategy: ResMut<TimeUpdateStrategy>,
    mut cameras: Query<&mut Camera>,
) {
    let left = record.request.ticks.start.saturating_sub(record.tick);
    let ticks = if record.warmup > 0 {
        record.warmup -= 1;
        0
    } else if left > 0 {
        TICKS_PER_SKIP.min(u32::try_from(left).unwrap_or(u32::MAX))
    } else {
        TICKS_PER_FRAME
    };
    record.tick += u64::from(ticks);
    *strategy = TimeUpdateStrategy::ManualDuration(TICK * ticks);
    let is_shown = record.warmup > 0 || record.tick >= record.request.ticks.start;
    for mut camera in &mut cameras {
        camera.is_active = is_shown;
    }
}

fn press(record: Res<Record>, mut keys: ResMut<ButtonInput<KeyCode>>, mut done: Local<usize>) {
    keys.release_all();
    while let Some((at, key)) = record.request.presses.get(*done)
        && *at <= record.tick
    {
        *done += 1;
        keys.press(code(*key));
    }
}

fn code(key: Key) -> KeyCode {
    match key {
        Key::C => KeyCode::KeyC,
        Key::F => KeyCode::KeyF,
        Key::One => KeyCode::Digit1,
        Key::Two => KeyCode::Digit2,
        Key::Three => KeyCode::Digit3,
        Key::F2 => KeyCode::F2,
        Key::Tab => KeyCode::Tab,
    }
}

fn take(mut commands: Commands, mut record: ResMut<Record>, mut exit: MessageWriter<AppExit>) {
    if record.tick >= record.request.ticks.end {
        if record.saved == record.taken {
            println!("recorded {} frames", record.saved);
            exit.write(AppExit::Success);
        }
        return;
    }
    if record.warmup > 0 || record.tick < record.request.ticks.start {
        return;
    }
    let path = record
        .request
        .directory
        .join(format!("{:05}.png", record.taken));
    record.taken += 1;
    commands.spawn(Screenshot::primary_window()).observe(
        move |captured: On<ScreenshotCaptured>,
              mut record: ResMut<Record>,
              mut exit: MessageWriter<AppExit>| {
            let image = captured.image.clone().try_into_dynamic();
            let saved = image
                .map_err(|error| format!("{error:?}"))
                .and_then(|image| {
                    let saved = image.to_rgb8().save(&path);
                    saved.map_err(|error| error.to_string())
                });
            match saved {
                Ok(()) => record.saved += 1,
                Err(error) => {
                    eprintln!("录屏失败：{error}");
                    exit.write(AppExit::error());
                }
            }
        },
    );
}
