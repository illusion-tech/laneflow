//! 停车的四步：预留、到达、停入、离场。停进车库的车看不见了，但还在，之后会从出口开出来。
#[path = "support/authoring.rs"]
mod authoring;
#[path = "support/bends.rs"]
mod bends;
#[path = "support/options.rs"]
mod options;
#[path = "support/orbit.rs"]
mod orbit;
#[path = "support/parking_capture.rs"]
mod parking_capture;
#[path = "support/parking_gui.rs"]
mod parking_gui;
#[path = "support/parking_host.rs"]
mod parking_host;
#[path = "support/parking_scene.rs"]
mod parking_scene;
#[path = "support/parking_script.rs"]
mod parking_script;
#[path = "support/pose.rs"]
mod pose;
#[path = "support/random.rs"]
#[allow(dead_code)]
mod random;
#[path = "support/ring.rs"]
mod ring;
#[path = "support/scene_loader.rs"]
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

const NAME: &str = "parking_lifecycle";
const DEFAULT_CAPTURE_TICK: u64 = 1_500;

fn main() -> Result<AppExit, Box<dyn Error>> {
    let options = options::from_command_line(NAME, parking_gui::HINTS, DEFAULT_CAPTURE_TICK)?;
    let Some(options) = options else {
        return Ok(AppExit::Success);
    };
    let scene = parking_scene::build(parking_scene::SceneConfig::new())?;
    let street = scene.street()?;
    let mut app = stage::window(NAME, &options);
    parking_host::install(&mut app, scene)?;
    parking_gui::install(&mut app, street);
    if let Some(capture) = options.capture {
        parking_capture::install(&mut app, capture);
    }
    Ok(app.run())
}
