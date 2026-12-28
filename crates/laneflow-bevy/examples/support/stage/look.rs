//! 深浅两种外观的颜色。运行中可以切换，材质就地改色。
use bevy::prelude::*;

use super::super::orbit::Orbit;

#[derive(Resource, Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Look {
    #[default]
    Light,
    Dark,
}

impl Look {
    pub fn is_dark(self) -> bool {
        self == Self::Dark
    }

    fn pick(self, light: u32, dark: u32) -> Color {
        let [_, r, g, b] = if self.is_dark() { dark } else { light }.to_be_bytes();
        Color::srgb_u8(r, g, b)
    }

    /// 车漆。
    pub fn paints(self) -> [[f32; 3]; 8] {
        let paints: [u32; 8] = if self.is_dark() {
            [
                0xc9ced6, 0xe8ebef, 0x59616d, 0xf4f5f7, 0x2a2f37, 0x17a392, 0x4a8ff0, 0x8d95a1,
            ]
        } else {
            [
                0x15181d, 0x20252c, 0x2b3038, 0xffffff, 0xf4f5f7, 0x0f8b7d, 0x3478d4, 0x8f97a3,
            ]
        };
        paints.map(|hex| {
            let [_, r, g, b] = hex.to_be_bytes();
            [r, g, b].map(|channel| f32::from(channel) / 255.0)
        })
    }
}

/// 画面里的一种东西。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Tint {
    Page,
    Plot,
    Section,
    Road,
    Walk,
    Island,
    Marking,
    Building,
    Window,
    Tree,
    Pole,
    /// 示例要强调的东西。
    Accent,
    Ink,
    FaintInk,
    /// 车灯照亮的路面，叠加在路面颜色上。
    Beam,
}

impl Tint {
    /// `haze` 是远看的程度：细小的标线和窗随距离融进背景，免得闪成锯齿。
    pub fn color(self, look: Look, haze: f32) -> Color {
        let faded = |own: Color, into: Self| own.mix(&into.color(look, 0.0), haze);
        match self {
            Self::Page => look.pick(0xfbfbfc, 0x08090b),
            Self::Plot => look.pick(0xe4e6e8, 0x3f434b),
            Self::Section => look.pick(0xc3c7cd, 0x1b1e23),
            Self::Road => look.pick(0xa3a7ae, 0x23262b),
            Self::Walk => look.pick(0xf4f5f6, 0x7d828b),
            Self::Island => look.pick(0xdfe5e1, 0x59675f),
            Self::Marking => faded(look.pick(0xffffff, 0xe6e9ee), Self::Road),
            Self::Building => look.pick(0xf7f8f9, 0x565c66),
            Self::Window => look
                .pick(0xf7f8f9, 0xe9cf9f)
                .mix(&look.pick(0xf7f8f9, 0x6e6a63), haze),
            Self::Tree => look.pick(0xeceeed, 0x53645b),
            Self::Pole => faded(look.pick(0x4b5058, 0x2b2f36), Self::Road),
            Self::Accent => look.pick(0xff5a1f, 0xff5a1f),
            Self::Ink => look.pick(0x15181d, 0xf1f3f6),
            Self::FaintInk => look.pick(0x5d646f, 0xa9b0ba),
            Self::Beam => Color::BLACK.mix(&look.pick(0x000000, 0xffffff), 1.0 - haze),
        }
    }
}

/// 各种东西的材质；切换外观时逐个改色。
#[derive(Resource, Default)]
pub(crate) struct Palette {
    materials: Vec<(Tint, Handle<StandardMaterial>)>,
}

impl Palette {
    /// 哑光材质，布景都用它。
    pub fn matte(
        &mut self,
        tint: Tint,
        materials: &mut Assets<StandardMaterial>,
    ) -> Handle<StandardMaterial> {
        self.custom(
            tint,
            materials,
            StandardMaterial {
                perceptual_roughness: 0.95,
                reflectance: 0.12,
                ..default()
            },
        )
    }

    /// 不受光照，颜色照原样显示。
    pub fn flat(
        &mut self,
        tint: Tint,
        materials: &mut Assets<StandardMaterial>,
    ) -> Handle<StandardMaterial> {
        self.custom(
            tint,
            materials,
            StandardMaterial {
                unlit: true,
                ..default()
            },
        )
    }

    pub fn custom(
        &mut self,
        tint: Tint,
        materials: &mut Assets<StandardMaterial>,
        material: StandardMaterial,
    ) -> Handle<StandardMaterial> {
        let handle = materials.add(material);
        self.materials.push((tint, handle.clone()));
        handle
    }
}

/// 远看时细节收起的程度，0 到 1。
pub(crate) fn haze(distance: f32) -> f32 {
    let share = ((distance - 260.0) / 700.0).clamp(0.0, 1.0);
    share * share * (3.0 - 2.0 * share) * 0.92
}

/// 屏幕文字的颜色。
#[derive(Component)]
pub(crate) struct Tinted(pub Tint);

/// 只在深色外观下出现的东西：亮着的窗。
#[derive(Component)]
pub(crate) struct AtNight;

pub(super) fn switch(keys: Res<ButtonInput<KeyCode>>, mut look: ResMut<Look>) {
    if keys.just_pressed(KeyCode::KeyN) {
        *look = if look.is_dark() {
            Look::Light
        } else {
            Look::Dark
        };
    }
}

/// 材质的颜色随外观和镜头远近变。
pub(super) fn repaint(
    look: Res<Look>,
    palette: Res<Palette>,
    cameras: Query<&Orbit>,
    mut last: Local<Option<f32>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let haze = cameras.iter().map(|orbit| haze(orbit.shown.distance)).sum();
    if *last == Some(haze) && !look.is_changed() {
        return;
    }
    *last = Some(haze);
    for (tint, handle) in &palette.materials {
        if let Some(mut material) = materials.get_mut(handle) {
            material.base_color = tint.color(*look, haze);
        }
    }
}

/// 日光、天光、背景和亮着的窗只随外观变。
pub(super) fn relight(
    look: Res<Look>,
    mut sun: Query<&mut DirectionalLight>,
    mut nights: Query<&mut Visibility, With<AtNight>>,
    mut commands: Commands,
) {
    if !look.is_changed() {
        return;
    }
    let (sunlight, sky, windows) = if look.is_dark() {
        (2_300.0, 620.0, Visibility::Inherited)
    } else {
        (1_900.0, 1_050.0, Visibility::Hidden)
    };
    for mut light in &mut sun {
        light.illuminance = sunlight;
        light.color = look.pick(0xfffcf8, 0xced7e8);
    }
    for mut visibility in &mut nights {
        *visibility = windows;
    }
    commands.insert_resource(ClearColor(Tint::Page.color(*look, 0.0)));
    commands.insert_resource(GlobalAmbientLight {
        color: look.pick(0xf8f9ff, 0xc9d2e2),
        brightness: sky,
        ..default()
    });
}

/// 屏幕文字和它的底色。
pub(super) fn reink(
    look: Res<Look>,
    mut texts: Query<(&Tinted, &mut TextColor, &mut BackgroundColor)>,
) {
    if !look.is_changed() {
        return;
    }
    for (tint, mut ink, mut paper) in &mut texts {
        ink.0 = tint.0.color(*look, 0.0);
        paper.0 = Tint::Page.color(*look, 0.0).with_alpha(0.86);
    }
}
