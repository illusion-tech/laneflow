use super::options::{Options, Reader, choice};

pub(super) const HELP: &str = "LaneFlow junction_debug
  --camera PRESET    junction | car | network (default: junction)
  --overlay          start with the diagnosis on (F2)
  --look LOOK        light | dark (default: light)
  --screenshot PATH  save a .png at --at-tick and exit
  --at-tick T        capture tick, requires --screenshot (default: 1800)
  --record DIR       save numbered frames for a recording, see site/README.md
  --help
Mouse: wheel zoom; left drag pan; right drag orbit
F2: why the car stops; Tab: next car; 1: junction; 2: network; N: light or dark";

/// 此时一辆车在待转区里等左转灯，另一辆刚通过。
const DEFAULT_CAPTURE_TICK: u64 = 1_800;
/// 稍晚一些车辆走完，窗口程序从头再来。
pub(super) const LAST_CAPTURE_TICK: u64 = 10_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum CameraPreset {
    /// 整个路口。
    #[default]
    Junction,
    /// 跟着诊断的那辆车，同时打开诊断。
    Car,
    /// 整张路网。
    Network,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct RunConfig {
    pub camera: CameraPreset,
    pub has_overlay: bool,
    pub options: Options,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Cli {
    Help,
    Run(RunConfig),
}

pub(super) fn parse(args: impl IntoIterator<Item = String>) -> Result<Cli, String> {
    let mut args = args.into_iter();
    let (mut help, mut has_overlay) = (false, false);
    let mut camera = None;
    let mut options = Reader::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" if !help => help = true,
            "--overlay" if !has_overlay => has_overlay = true,
            "--camera" if camera.is_none() => {
                let presets = [
                    ("junction", CameraPreset::Junction),
                    ("car", CameraPreset::Car),
                    ("network", CameraPreset::Network),
                ];
                camera = Some(choice(&arg, args.next(), &presets)?);
            }
            _ => options.read(&arg, &mut args)?,
        }
    }
    let options = options.finish(DEFAULT_CAPTURE_TICK)?;
    let is_late = |capture: &super::options::CaptureRequest| capture.tick > LAST_CAPTURE_TICK;
    if options.capture.as_ref().is_some_and(is_late) {
        return Err(format!("--at-tick 上限为 {LAST_CAPTURE_TICK}"));
    }
    if help {
        return Ok(Cli::Help);
    }
    let camera = camera.unwrap_or_default();
    Ok(Cli::Run(RunConfig {
        camera,
        has_overlay: has_overlay || camera == CameraPreset::Car,
        options,
    }))
}
