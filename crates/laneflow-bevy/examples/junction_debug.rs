//! 这辆车为什么停在这里：按 F2 标出它的路径、前方的门、冲突区和待转区，并写出原因。
#[path = "support/junction_cli.rs"]
mod junction_cli;
#[path = "support/junction_debug_scene.rs"]
#[allow(dead_code)]
mod junction_debug_scene;
#[path = "support/junction_diagnosis.rs"]
mod junction_diagnosis;
#[path = "support/junction_gui.rs"]
mod junction_gui;
#[path = "support/junction_host.rs"]
mod junction_host;
#[path = "support/junction_marks.rs"]
mod junction_marks;
#[path = "support/options.rs"]
mod options;
#[path = "support/orbit.rs"]
mod orbit;
#[path = "support/pose.rs"]
mod pose;
#[path = "support/random.rs"]
#[allow(dead_code)]
mod random;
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
    let config = match junction_cli::parse(std::env::args().skip(1))? {
        junction_cli::Cli::Help => {
            println!("{}", junction_cli::HELP);
            return Ok(AppExit::Success);
        }
        junction_cli::Cli::Run(config) => config,
    };
    let scene = junction_debug_scene::build()?;
    let revision = scene.session.world().revision();
    let street = street::Street::read(&revision, junction_debug_scene::LANE_WIDTH)?;
    let mut app = stage::window("junction_debug", &config.options);
    junction_host::install(&mut app, scene, config.has_overlay)?;
    junction_gui::install(&mut app, street, config.camera)?;
    if let Some(capture) = config.options.capture {
        junction_gui::install_capture(&mut app, capture);
    }
    Ok(app.run())
}
