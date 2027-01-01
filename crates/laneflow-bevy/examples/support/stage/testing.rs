//! 各示例的测试共用：不开窗口，装上同一套系统。
use bevy::{
    camera::visibility::VisibilityPlugin,
    ecs::schedule::Schedules,
    log::LogPlugin,
    render::{RenderPlugin, settings::WgpuSettings},
    time::TimeUpdateStrategy,
    winit::WinitPlugin,
};

use super::{super::orbit::Shot, *};

/// 与窗口程序相同的插件，只是没有窗口和显卡，时间也停着。
pub(crate) fn app(install: impl Fn(&mut App)) -> App {
    let settings = WgpuSettings {
        backends: None,
        ..default()
    };
    let plugins = DefaultPlugins.set(RenderPlugin {
        render_creation: settings.into(),
        ..default()
    });
    let mut app = App::new();
    app.add_plugins(plugins.disable::<WinitPlugin>().disable::<LogPlugin>())
        .insert_resource(TimeUpdateStrategy::ManualDuration(default()));
    install(&mut app);
    app.finish();
    app.cleanup();
    app
}

/// 加上 `reverse` 的约束之后，`PostUpdate` 还排得出顺序。
fn can_run(install: impl Fn(&mut App), reverse: impl Fn(&mut App)) -> bool {
    let mut app = App::new();
    app.add_plugins((TransformPlugin, AssetPlugin::default(), VisibilityPlugin))
        .init_asset::<Mesh>();
    install(&mut app);
    reverse(&mut app);
    let mut schedules = app.world_mut().resource_mut::<Schedules>();
    let mut schedule = schedules.remove(PostUpdate).unwrap();
    schedule.initialize(app.world_mut()).is_ok()
}

/// 核对 `system` 确实排在位置传递与网格上传之前：加上相反的约束，调度图必须成环。
pub(crate) fn assert_placed<M>(
    install: impl Fn(&mut App),
    system: impl IntoSystemSet<M, Set: Clone>,
) {
    let system = system.into_system_set();
    assert!(can_run(&install, |_| ()));
    assert!(!can_run(&install, |app| {
        app.configure_sets(
            PostUpdate,
            TransformSystems::Propagate.before(system.clone()),
        );
    }));
    assert!(!can_run(&install, |app| {
        app.configure_sets(PostUpdate, AssetEventSystems.before(system.clone()));
    }));
}

/// 第一帧画出来时，左上角已经写着这一帧的数据 `wanted`，而且看得见。
pub(crate) fn assert_captioned(install: impl Fn(&mut App), wanted: impl Fn(&World) -> String) {
    let mut app = app(install);
    app.update();
    let mut captions = app
        .world_mut()
        .query_filtered::<(&Text, &InheritedVisibility), With<caption::Caption>>();
    let (text, is_visible) = captions.single(app.world()).unwrap();
    assert!(!text.is_empty());
    assert_eq!(text.0, wanted(app.world()));
    assert!(is_visible.get());
}

/// 镜头拉到远处时，画面上的车是原尺寸的多少倍。
pub(crate) fn scale_from_afar(install: impl Fn(&mut App)) -> f32 {
    /// 到这么远，车已经放大到头（米）。
    const AWAY: f32 = 1_000.0;
    let mut app = app(install);
    app.update();
    let mut orbits = app.world_mut().query::<&mut Orbit>();
    orbits.single_mut(app.world_mut()).unwrap().shown.distance = AWAY;
    app.update();
    let mut cars = app
        .world_mut()
        .query_filtered::<&Transform, With<cars::Car>>();
    let scales: Vec<_> = cars.iter(app.world()).map(|car| car.scale).collect();
    assert!(!scales.is_empty());
    assert!(
        scales
            .iter()
            .all(|scale| *scale == Vec3::splat(scales[0].x))
    );
    scales[0].x
}

fn empty_stage(app: &mut App) {
    let shot = Shot::near(Vec3::ZERO);
    prepare(app, Orbit::new(shot, Vec2::ZERO, Vec2::ONE), "");
}

#[test]
fn a_caption_appears_and_disappears_with_its_text_in_the_same_frame() {
    #[derive(Resource, Default)]
    struct Wanted(&'static str);
    let mut app = app(|app| {
        empty_stage(app);
        let write = |wanted: Res<Wanted>, mut text: Single<&mut Text, With<caption::Caption>>| {
            text.0 = wanted.0.into();
        };
        app.init_resource::<Wanted>()
            .add_systems(PostUpdate, write.in_set(Captioned));
    });
    let mut captions = app
        .world_mut()
        .query_filtered::<&InheritedVisibility, With<caption::Caption>>();
    for text in ["1 car", "", "2 cars", "3 cars", ""] {
        app.insert_resource(Wanted(text));
        app.update();
        let is_visible = captions.single(app.world()).unwrap().get();
        assert_eq!(is_visible, !text.is_empty(), "{text:?}");
    }
}

/// 上一个测试只覆盖调度器恰好选中的一种顺序；反向约束成环才说明顺序是强制的。
#[test]
fn a_caption_is_hidden_after_it_is_written_and_before_the_frame_is_drawn() {
    let hide = || caption::hide_when_empty.into_system_set();
    assert!(can_run(empty_stage, |_| ()));
    assert!(!can_run(empty_stage, |app| {
        app.configure_sets(PostUpdate, Captioned.after(hide()));
    }));
    assert!(!can_run(empty_stage, |app| {
        app.configure_sets(PostUpdate, UiSystems::Prepare.before(hide()));
    }));
    assert!(!can_run(empty_stage, |app| {
        app.configure_sets(
            PostUpdate,
            VisibilitySystems::VisibilityPropagate.before(hide()),
        );
    }));
}
