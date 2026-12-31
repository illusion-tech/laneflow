use super::{
    district::Size,
    options::{Options, Reader, choice},
};

pub(super) const HELP: &str = "LaneFlow culling_extraction
  --size SIZE        small | large (default: small); 20 or 100 junctions
  --camera PRESET    junction | district | frozen (default: junction)
  --look LOOK        light | dark (default: light)
  --screenshot PATH  save a .png at --at-tick and exit
  --at-tick T        capture tick, requires --screenshot (default: 1500)
  --record DIR       save numbered frames for a recording, see site/README.md
  --help
Mouse: wheel zoom; left drag pan; right drag orbit
F: freeze the selection view; 1: junction; 2: district; N: light or dark";

const DEFAULT_CAPTURE_TICK: u64 = 1_500;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum CameraPreset {
    /// 近看一个路口。
    #[default]
    Junction,
    /// 整片城区。
    District,
    /// 选择视域停在一个路口，镜头看整片城区，隐藏的结果直接可见。
    Frozen,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct RunConfig {
    pub size: Size,
    pub camera: CameraPreset,
    pub options: Options,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Cli {
    Help,
    Run(RunConfig),
}

pub(super) fn parse(args: impl IntoIterator<Item = String>) -> Result<Cli, String> {
    let mut args = args.into_iter();
    let mut help = false;
    let mut size = None;
    let mut camera = None;
    let mut options = Reader::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" if !help => help = true,
            "--size" if size.is_none() => {
                let sizes = [("small", Size::Small), ("large", Size::Large)];
                size = Some(choice(&arg, args.next(), &sizes)?);
            }
            "--camera" if camera.is_none() => {
                let presets = [
                    ("junction", CameraPreset::Junction),
                    ("district", CameraPreset::District),
                    ("frozen", CameraPreset::Frozen),
                ];
                camera = Some(choice(&arg, args.next(), &presets)?);
            }
            _ => options.read(&arg, &mut args)?,
        }
    }
    let options = options.finish(DEFAULT_CAPTURE_TICK)?;
    if help {
        return Ok(Cli::Help);
    }
    Ok(Cli::Run(RunConfig {
        size: size.unwrap_or_default(),
        camera: camera.unwrap_or_default(),
        options,
    }))
}
