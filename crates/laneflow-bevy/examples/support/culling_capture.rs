//! 出图前核对屏幕文字与同帧摘要一致。
use bevy::prelude::*;

use super::{
    culling_host::Summary,
    options::CaptureRequest,
    stage::{caption::Caption, capture},
};

pub(super) fn install(app: &mut App, request: CaptureRequest) {
    capture::install(app, request, check);
}

fn check(world: &mut World) -> Result<String, String> {
    let summary = world.resource::<Summary>().current.clone();
    let summary = summary.ok_or("没有同帧摘要")?;
    let mut text = world.query_filtered::<&Text, With<Caption>>();
    if text.single(world).map(|text| &text.0).ok() != Some(&summary.hud()) {
        return Err("屏幕文字与同帧摘要不符".into());
    }
    Ok(format!(
        "frame={} vehicles={} selected={} output={}",
        summary.frame, summary.total, summary.selected, summary.output
    ))
}
