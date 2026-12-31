//! 出图时屏幕上应当写着什么：由同一帧的摘要给出。
use bevy::prelude::*;

use super::{
    culling_host::Summary,
    options::CaptureRequest,
    stage::capture::{self, Reading},
};

pub(super) fn install(app: &mut App, request: CaptureRequest) {
    capture::install(app, request, read);
}

fn read(world: &World) -> Result<Reading, String> {
    let summary = world.resource::<Summary>().current.as_ref();
    let summary = summary.ok_or("没有本帧摘要")?;
    Ok(Reading {
        text: summary.hud(),
        note: format!(
            "frame={} vehicles={} selected={} output={}",
            summary.frame, summary.total, summary.selected, summary.output
        ),
    })
}
