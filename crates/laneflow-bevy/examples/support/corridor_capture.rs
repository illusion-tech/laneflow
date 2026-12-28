//! 按验收脚本推进到目标 Tick，核对屏幕文字与同帧摘要一致，存图并写出同名 TOML 摘要。
use bevy::prelude::*;

use super::{
    corridor_host::{self as host, Summary},
    corridor_replay::{self as replay, ReplayClock},
    options::CaptureRequest,
    stage::{self, caption::Caption, capture},
};

#[derive(Resource)]
struct Capture {
    request: CaptureRequest,
    is_done: bool,
}

pub(super) fn install(app: &mut App, request: CaptureRequest) {
    replay::install(app, ReplayClock::new(request.tick));
    app.insert_resource(Capture {
        request,
        is_done: false,
    })
    .add_systems(PostUpdate, shoot.after(stage::Captioned));
}

fn shoot(world: &mut World) {
    if world.resource::<Capture>().is_done {
        return;
    }
    let Some(summary) = world.resource::<Summary>().current.clone() else {
        return;
    };
    if !world.resource::<ReplayClock>().ready(&summary) {
        return;
    }
    let mut text = world.query_filtered::<&Text, With<Caption>>();
    if text.single(world).map(|text| &text.0).ok() != Some(&summary.hud()) {
        host::fail(world, host::Stage::Presentation, "截图 HUD 与同帧摘要不符");
        host::exit_on_failure(world);
        return;
    }
    let mut capture = world.resource_mut::<Capture>();
    capture.is_done = true;
    let path = capture.request.path.clone();
    println!("capture frame={} {}", summary.frame, summary.log());
    let evidence = replay::evidence(&summary);
    let evidence_path = path.with_extension("toml");
    capture::shoot(world, path, move || {
        Ok(std::fs::write(&evidence_path, &evidence)?)
    });
}
