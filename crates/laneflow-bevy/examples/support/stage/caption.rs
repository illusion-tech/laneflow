//! 屏幕文字：左上角一行数字，左下角一行按键提示。完整的诊断写到日志里。
use bevy::prelude::*;

use super::look::{Tint, Tinted};

/// 左上角的数字，由示例填写。
#[derive(Component)]
pub(crate) struct Caption;

pub(super) fn spawn(commands: &mut Commands, hints: &str) {
    let line = |text: &str, size: f32, tint, place: Node| {
        (
            Text::new(text),
            TextFont {
                font_size: FontSize::Px(size),
                ..default()
            },
            TextColor::default(),
            Tinted(tint),
            BackgroundColor::default(),
            place,
        )
    };
    let corner = Node {
        position_type: PositionType::Absolute,
        left: px(20),
        padding: UiRect::axes(px(14), px(9)),
        border_radius: BorderRadius::all(px(10)),
        ..default()
    };
    commands.spawn((
        line(
            "",
            22.0,
            Tint::Ink,
            Node {
                top: px(20),
                ..corner.clone()
            },
        ),
        Caption,
    ));
    commands.spawn(line(
        hints,
        14.0,
        Tint::FaintInk,
        Node {
            bottom: px(20),
            ..corner
        },
    ));
}

/// 核对左上角恰好有一行字，写的正是 `wanted`。
pub(super) fn verify(world: &mut World, wanted: &str) -> Result<(), String> {
    let mut captions = world.query_filtered::<&Text, With<Caption>>();
    let shown: Vec<_> = captions.iter(world).map(|text| text.as_str()).collect();
    if shown == [wanted] {
        Ok(())
    } else {
        Err(format!("屏幕文字是 {shown:?}，这一帧的数据是 {wanted:?}"))
    }
}

type Rewritten = (With<Caption>, Changed<Text>);

/// 没有数字可写时，连同底色一起收起。
pub(super) fn hide_when_empty(mut captions: Query<(&Text, &mut Visibility), Rewritten>) {
    for (text, mut visibility) in &mut captions {
        visibility.set_if_neq(if text.is_empty() {
            Visibility::Hidden
        } else {
            Visibility::Inherited
        });
    }
}
