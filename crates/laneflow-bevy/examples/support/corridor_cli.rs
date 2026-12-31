use laneflow_scenario::signalized_corridor::CorridorPopulationConfig;

use super::options::{Options, Reader, choice, number};

pub(super) const HELP: &str = "LaneFlow corridor_traffic
  --vehicles N       50..=200 (default: 100)
  --seed S           decimal u64 (default: 0)
  --camera PRESET    car | corridor (default: car)
  --look LOOK        light | dark (default: light)
  --screenshot PATH  save a .png and a same-frame .toml at --at-tick and exit
  --at-tick T        capture tick, requires --screenshot (default: 12000)
  --record DIR       save numbered frames for a recording, see site/README.md
  --help
Mouse: wheel zoom; left drag pan; right drag orbit
1: follow a car; 2: whole corridor; N: light or dark";

pub(super) const DEFAULT_CAPTURE_TICK: u64 = 12_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum CameraPreset {
    /// 跟着一辆车走完全程，再从入口跟起。
    #[default]
    Car,
    /// 整条走廊。
    Corridor,
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct RunConfig {
    pub population: CorridorPopulationConfig,
    pub camera: CameraPreset,
    pub options: Options,
}

#[derive(Debug, PartialEq)]
pub(super) enum Cli {
    Help,
    Run(RunConfig),
}

pub(super) fn parse(args: impl IntoIterator<Item = String>) -> Result<Cli, String> {
    let mut args = args.into_iter();
    let mut help = false;
    let (mut vehicles, mut seed, mut camera) = (None, None, None);
    let mut options = Reader::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" if !help => help = true,
            "--vehicles" if vehicles.is_none() => vehicles = Some(number(&arg, args.next())?),
            "--seed" if seed.is_none() => seed = Some(number(&arg, args.next())?),
            "--camera" if camera.is_none() => {
                let presets = [
                    ("car", CameraPreset::Car),
                    ("corridor", CameraPreset::Corridor),
                ];
                camera = Some(choice(&arg, args.next(), &presets)?);
            }
            _ => options.read(&arg, &mut args)?,
        }
    }
    let target = usize::try_from(vehicles.unwrap_or(100)).map_err(|_| "人口溢出")?;
    let population = CorridorPopulationConfig::try_new(target, seed.unwrap_or(0))
        .map_err(|error| error.to_string())?;
    let options = options.finish(DEFAULT_CAPTURE_TICK)?;
    if help {
        return Ok(Cli::Help);
    }
    Ok(Cli::Run(RunConfig {
        population,
        camera: camera.unwrap_or_default(),
        options,
    }))
}
