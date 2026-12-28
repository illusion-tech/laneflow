//! 车流一直跑下去：固定数量的车，走完全程就从入口重新出发，身份和数量都不乱。
#[path = "support/corridor_capture.rs"]
mod corridor_capture;
#[path = "support/corridor_cli.rs"]
mod corridor_cli;
#[path = "support/corridor_gui.rs"]
mod corridor_gui;
#[path = "support/corridor_host.rs"]
mod corridor_host;
#[path = "support/corridor_replay.rs"]
mod corridor_replay;
#[path = "support/corridor_scene.rs"]
mod corridor_scene;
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
#[cfg(test)]
#[path = "support/corridor_tests.rs"]
mod tests;
#[path = "support/vehicle_body.rs"]
mod vehicle_body;
#[path = "support/vehicle_models.rs"]
mod vehicle_models;

use bevy::prelude::*;
use std::error::Error;

fn main() -> Result<AppExit, Box<dyn Error>> {
    let config = match corridor_cli::parse(std::env::args().skip(1))? {
        corridor_cli::Cli::Help => {
            println!("{}", corridor_cli::HELP);
            return Ok(AppExit::Success);
        }
        corridor_cli::Cli::Run(config) => config,
    };
    let scene = corridor_scene::build(config.population)?;
    let street = corridor_scene::street(&scene.session.world().revision())?;
    let mut app = stage::window("corridor_traffic", &config.options);
    corridor_host::install(&mut app, scene)?;
    corridor_gui::install(&mut app, street, config.camera)?;
    if let Some(capture) = config.options.capture {
        corridor_capture::install(&mut app, capture);
    }
    Ok(app.run())
}
