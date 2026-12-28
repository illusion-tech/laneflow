//! 深浅两种外观的颜色。运行中可以切换，材质就地改色。
//!
//! 布景接近黑白，只靠明暗分清路、人行道和楼；彩色留给车、信号灯和示例要强调的东西。
//! 颜色对照渲染出的画面挑选，不由公式算出。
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

    fn pick(self, shades: Shades) -> Color {
        let [r, g, b] = self.channels(shades);
        Color::srgb_u8(r, g, b)
    }

    fn channels(self, Shades { light, dark }: Shades) -> [u8; 3] {
        let [_, r, g, b] = if self.is_dark() { dark } else { light }.to_be_bytes();
        [r, g, b]
    }

    /// 车漆。
    pub fn paints(self) -> [[f32; 3]; 8] {
        PAINTS.map(|paint| {
            let channels = self.channels(paint);
            channels.map(|channel| f32::from(channel) / 255.0)
        })
    }
}

/// 同一种东西在浅色与深色外观下的颜色，写作 `0xRRGGBB`（sRGB），即网页上的 `#rrggbb`。
#[derive(Clone, Copy)]
struct Shades {
    light: u32,
    dark: u32,
}

const fn shades(light: u32, dark: u32) -> Shades {
    Shades { light, dark }
}

/// 车漆。多数车没有彩色：浅色外观下以黑白为主，深色外观下黑车看不清，换成银灰。
const PAINTS: [Shades; 8] = [
    shades(0x15181d, 0xc9ced6),
    shades(0x20252c, 0xe8ebef),
    shades(0x2b3038, 0x59616d),
    shades(0xffffff, 0xf4f5f7),
    shades(0xf4f5f7, 0x2a2f37),
    // 青、蓝。
    shades(0x0f8b7d, 0x17a392),
    shades(0x3478d4, 0x4a8ff0),
    shades(0x8f97a3, 0x8d95a1),
];

/// 日光与天光：浅色外观接近白光，深色外观偏冷，像月夜。
const SUNLIGHT: Shades = shades(0xfffcf8, 0xced7e8);
const SKYLIGHT: Shades = shades(0xf8f9ff, 0xc9d2e2);

/// 画面里的一种东西。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Tint {
    /// 背景，与网站页面的底色相同。
    Page,
    /// 地块的地面。
    Plot,
    /// 沙盘底板的侧面。
    Section,
    /// 车行道路面。
    Road,
    /// 人行道。
    Walk,
    /// 中央分隔带，略偏绿。
    Island,
    /// 路面标线。
    Marking,
    Building,
    /// 亮着的窗，只在深色外观下出现。
    Window,
    /// 楼的门洞；夜里里面亮着灯。
    Gate,
    Tree,
    /// 信号灯杆和灯箱。
    Pole,
    /// 示例要强调的东西。
    Accent,
    /// 屏幕文字，以及不强调的标记。
    Ink,
    /// 屏幕上次要的文字。
    FaintInk,
    /// 车灯照亮的路面，叠加在路面颜色上。
    Beam,
}

impl Tint {
    /// 近看时的颜色：前一个用于浅色外观，后一个用于深色外观。
    const fn near(self) -> Shades {
        match self {
            Self::Page => shades(0xfbfbfc, 0x08090b),
            Self::Plot => shades(0xe4e6e8, 0x3f434b),
            // 侧面背光，画面上比这里暗；再深就和路面一个颜色，像边上多了一条路。
            Self::Section => shades(0xd3d6db, 0x1b1e23),
            Self::Road => shades(0xa3a7ae, 0x23262b),
            Self::Walk => shades(0xf4f5f6, 0x7d828b),
            Self::Island => shades(0xdfe5e1, 0x59675f),
            Self::Marking => shades(0xffffff, 0xe6e9ee),
            Self::Building => shades(0xf7f8f9, 0x565c66),
            Self::Window => shades(0xf7f8f9, 0xe9cf9f),
            Self::Gate => shades(0x4b5058, 0xe9cf9f),
            Self::Tree => shades(0xeceeed, 0x53645b),
            Self::Pole => shades(0x4b5058, 0x2b2f36),
            Self::Accent => shades(0xff5a1f, 0xff5a1f),
            Self::Ink => shades(0x15181d, 0xf1f3f6),
            Self::FaintInk => shades(0x5d646f, 0xa9b0ba),
            // 白天不开灯：叠加黑色等于没有。
            Self::Beam => shades(0x000000, 0xffffff),
        }
    }

    /// 远看时融进的颜色。只有细小的东西需要，免得闪成锯齿。
    const fn far(self) -> Option<Shades> {
        match self {
            Self::Marking | Self::Pole => Some(Self::Road.near()),
            // 分不清一扇扇窗时，楼面整体泛着微光。
            Self::Window => Some(shades(0xf7f8f9, 0x6e6a63)),
            _ => None,
        }
    }

    /// `haze` 是远看的程度，见 [`haze`]。
    pub fn color(self, look: Look, haze: f32) -> Color {
        let near = look.pick(self.near());
        if self == Self::Beam {
            // 光斑是叠加上去的，变暗就是收起。
            return Color::BLACK.mix(&near, 1.0 - haze);
        }
        self.far()
            .map_or(near, |far| near.mix(&look.pick(far), haze))
    }
}

/// 各种东西的材质；切换外观时逐个改色。
#[derive(Resource, Default)]
pub(crate) struct Palette {
    paints: Vec<Paint>,
    /// 现在的外观和远近，后来才加进来的材质按它上色。
    look: Look,
    haze: f32,
}

struct Paint {
    tint: Tint,
    /// 颜色和质地都相同的东西共用一个材质；单独调的没有质地，不共用。
    finish: Option<Finish>,
    handle: Handle<StandardMaterial>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Finish {
    Matte,
    Flat,
}

impl Palette {
    /// 哑光材质，布景都用它。
    pub fn matte(
        &mut self,
        tint: Tint,
        materials: &mut Assets<StandardMaterial>,
    ) -> Handle<StandardMaterial> {
        self.shared(tint, Finish::Matte, materials)
    }

    /// 不受光照，颜色照原样显示。
    pub fn flat(
        &mut self,
        tint: Tint,
        materials: &mut Assets<StandardMaterial>,
    ) -> Handle<StandardMaterial> {
        self.shared(tint, Finish::Flat, materials)
    }

    fn shared(
        &mut self,
        tint: Tint,
        finish: Finish,
        materials: &mut Assets<StandardMaterial>,
    ) -> Handle<StandardMaterial> {
        let mut known = self.paints.iter();
        let known = known.find(|paint| paint.tint == tint && paint.finish == Some(finish));
        if let Some(known) = known {
            return known.handle.clone();
        }
        let material = match finish {
            Finish::Matte => StandardMaterial {
                perceptual_roughness: 0.95,
                reflectance: 0.12,
                ..default()
            },
            Finish::Flat => StandardMaterial {
                unlit: true,
                ..default()
            },
        };
        self.add(tint, Some(finish), materials, material)
    }

    pub fn custom(
        &mut self,
        tint: Tint,
        materials: &mut Assets<StandardMaterial>,
        material: StandardMaterial,
    ) -> Handle<StandardMaterial> {
        self.add(tint, None, materials, material)
    }

    fn add(
        &mut self,
        tint: Tint,
        finish: Option<Finish>,
        materials: &mut Assets<StandardMaterial>,
        material: StandardMaterial,
    ) -> Handle<StandardMaterial> {
        let handle = materials.add(StandardMaterial {
            base_color: tint.color(self.look, self.haze),
            ..material
        });
        self.paints.push(Paint {
            tint,
            finish,
            handle: handle.clone(),
        });
        handle
    }
}

/// 镜头离焦点多远时细节开始收起、收到最少（米）。
const CLEAR: f32 = 260.0;
const HAZY: f32 = 960.0;
/// 最多收起这么多，标线留一点痕迹，看得出车道。
const MOST: f32 = 0.92;

/// 远看时细节收起的程度，从 0 平滑增加到 [`MOST`]。
pub(crate) fn haze(distance: f32) -> f32 {
    let share = ((distance - CLEAR) / (HAZY - CLEAR)).clamp(0.0, 1.0);
    share * share * (3.0 - 2.0 * share) * MOST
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
    mut palette: ResMut<Palette>,
    cameras: Query<&Orbit>,
    mut last: Local<Option<f32>>,
    mut materials: ResMut<Assets<StandardMaterial>>,
) {
    let haze = cameras.iter().map(|orbit| haze(orbit.shown.distance)).sum();
    if *last == Some(haze) && !look.is_changed() {
        return;
    }
    *last = Some(haze);
    (palette.look, palette.haze) = (*look, haze);
    for paint in &palette.paints {
        if let Some(mut material) = materials.get_mut(&paint.handle) {
            material.base_color = paint.tint.color(*look, haze);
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
    // 日光的照度（勒克斯）与天光的亮度（坎德拉每平方米）。深色外观
    // 靠材质变暗，日光不减，只减天光，明暗才分明。
    let (sunlight, sky, windows) = if look.is_dark() {
        (2_300.0, 620.0, Visibility::Inherited)
    } else {
        (1_900.0, 1_050.0, Visibility::Hidden)
    };
    for mut light in &mut sun {
        light.illuminance = sunlight;
        light.color = look.pick(SUNLIGHT);
    }
    for mut visibility in &mut nights {
        *visibility = windows;
    }
    commands.insert_resource(ClearColor(Tint::Page.color(*look, 0.0)));
    commands.insert_resource(GlobalAmbientLight {
        color: look.pick(SKYLIGHT),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_material_added_later_has_its_colour_at_once_and_is_shared() {
        let mut materials = Assets::<StandardMaterial>::default();
        let mut palette = Palette {
            look: Look::Dark,
            haze: 0.5,
            ..default()
        };
        let flat = palette.flat(Tint::FaintInk, &mut materials);
        let wanted = Tint::FaintInk.color(Look::Dark, 0.5);
        assert_eq!(materials.get(&flat).unwrap().base_color, wanted);
        assert_eq!(palette.flat(Tint::FaintInk, &mut materials), flat);
        assert_ne!(palette.matte(Tint::FaintInk, &mut materials), flat);
        assert_eq!(materials.len(), 2);
    }
}
