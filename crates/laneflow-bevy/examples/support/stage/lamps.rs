//! 信号灯：每个灯头红、黄、绿三盏，每帧按已提交的信号组状态点亮其中一盏。
use bevy::{light::NotShadowCaster, prelude::*};
use laneflow_bevy::LaneFlowSession;
use laneflow_static_contract::SignalAspect;

use super::{super::street::signals::Head, scenery::Paving};

const ORDER: [SignalAspect; 3] = [SignalAspect::Red, SignalAspect::Yellow, SignalAspect::Green];
/// 相邻两盏灯的间隔与灯的半径（米）。
const PITCH: f32 = 0.54;
const RADIUS: f32 = 0.24;

#[derive(Component)]
pub(super) struct Lamp {
    group: u32,
    aspect: SignalAspect,
}

/// 点亮时按 `ORDER` 排列的三种材质，与熄灭时的一种。
#[derive(Resource)]
pub(super) struct Glass {
    lit: [Handle<StandardMaterial>; 3],
    out: Handle<StandardMaterial>,
}

pub(super) fn spawn(
    commands: &mut Commands,
    meshes: &mut Assets<Mesh>,
    materials: &mut Assets<StandardMaterial>,
    heads: &[Head],
) {
    let mut glass = |hex: u32| {
        let [_, r, g, b] = hex.to_be_bytes();
        materials.add(StandardMaterial {
            base_color: Color::srgb_u8(r, g, b),
            unlit: true,
            ..default()
        })
    };
    let glass = Glass {
        lit: [0xff3b30, 0xffb020, 0x22c55e].map(&mut glass),
        out: glass(0x14171b),
    };
    let disc = meshes.add(Circle::new(RADIUS).mesh().resolution(20));
    for head in heads {
        let place = Transform::IDENTITY.looking_to(-head.facing, Vec3::Y);
        for (index, aspect) in ORDER.into_iter().enumerate() {
            let up = Vec3::Y * (1.0 - index as f32) * PITCH;
            commands.spawn((
                Lamp {
                    group: head.group,
                    aspect,
                },
                Paving,
                Mesh3d(disc.clone()),
                MeshMaterial3d(glass.out.clone()),
                place.with_translation(head.at + up),
                NotShadowCaster,
            ));
        }
    }
    commands.insert_resource(glass);
}

pub(super) fn show(
    session: Res<LaneFlowSession>,
    glass: Option<Res<Glass>>,
    mut lamps: Query<(&Lamp, &mut MeshMaterial3d<StandardMaterial>)>,
) {
    let Some(glass) = glass else {
        return;
    };
    let signals = session.world().committed_signal_groups();
    for (lamp, mut material) in &mut lamps {
        // 信号组按序号排列。
        let current = signals.as_slice().get(lamp.group as usize);
        let is_lit = current.is_some_and(|(_, aspect)| *aspect == lamp.aspect);
        let wanted = if is_lit {
            let index = ORDER.iter().position(|one| *one == lamp.aspect);
            &glass.lit[index.unwrap_or_default()]
        } else {
            &glass.out
        };
        if material.0 != *wanted {
            material.0 = wanted.clone();
        }
    }
}
