//! 只提取视野里的车：先保守地选出可能看见的，隐藏时保留身份，并定期与全量提取对照。
#[path = "support/culling_capture.rs"]
mod culling_capture;
#[path = "support/culling_cli.rs"]
mod culling_cli;
#[path = "support/culling_gui.rs"]
mod culling_gui;
#[path = "support/culling_host.rs"]
mod culling_host;
#[path = "support/culling_scene.rs"]
mod culling_scene;
#[path = "support/culling_view.rs"]
mod culling_view;
#[path = "support/district.rs"]
mod district;
#[path = "support/options.rs"]
mod options;
#[path = "support/orbit.rs"]
mod orbit;
#[path = "support/pose.rs"]
mod pose;
#[path = "support/random.rs"]
mod random;
#[path = "support/scene_loader.rs"]
#[allow(dead_code)]
mod scene_loader;
#[path = "support/stage/mod.rs"]
mod stage;
#[path = "support/street/mod.rs"]
mod street;
#[path = "support/vehicle_body.rs"]
mod vehicle_body;
#[path = "support/vehicle_models.rs"]
mod vehicle_models;

use bevy::prelude::*;
use std::error::Error;

fn main() -> Result<AppExit, Box<dyn Error>> {
    let config = match culling_cli::parse(std::env::args().skip(1))? {
        culling_cli::Cli::Help => {
            println!("{}", culling_cli::HELP);
            return Ok(AppExit::Success);
        }
        culling_cli::Cli::Run(config) => config,
    };
    let district = district::network(config.size)?;
    let street = street::Street::read(&district.revision, district::LANE_WIDTH)?;
    let scene = culling_scene::build(&district, culling_scene::SceneConfig::default())?;
    let mut app = stage::window("culling_extraction", &config.options);
    culling_host::install(&mut app, scene, culling_view::ViewVolume::ALL)?;
    culling_gui::install(&mut app, street, config.camera)?;
    if let Some(capture) = config.options.capture {
        culling_capture::install(&mut app, capture);
    }
    Ok(app.run())
}
