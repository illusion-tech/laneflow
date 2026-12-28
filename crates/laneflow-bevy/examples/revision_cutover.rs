//! 程序运行时换一张路网：路上的车接着开，身份不变；路面换成新的。
#[path = "support/authoring.rs"]
mod authoring;
#[path = "support/bends.rs"]
mod bends;
#[path = "support/cutover_capture.rs"]
mod cutover_capture;
#[path = "support/cutover_cli.rs"]
mod cutover_cli;
#[path = "support/cutover_gui.rs"]
mod cutover_gui;
#[path = "support/cutover_host.rs"]
mod cutover_host;
#[path = "support/cutover_scene.rs"]
mod cutover_scene;
#[path = "support/options.rs"]
mod options;
#[path = "support/orbit.rs"]
mod orbit;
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

fn main() -> Result<AppExit, Box<dyn Error>> {
    let cutover_cli::Cli::Run { cutovers, options } = cutover_cli::parse(std::env::args().skip(1))?
    else {
        println!("{}", cutover_cli::HELP);
        return Ok(AppExit::Success);
    };
    let mut app = stage::window("revision_cutover", &options);
    cutover_host::install(&mut app, cutover_scene::build()?, cutovers)?;
    cutover_gui::install(&mut app);
    if let Some(capture) = options.capture {
        cutover_capture::install(&mut app, capture);
    }
    Ok(app.run())
}
