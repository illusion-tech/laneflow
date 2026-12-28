use std::path::PathBuf;

use super::district::Size;

pub(super) const HELP: &str = "LaneFlow culling_extraction
  --size SIZE        small | large (default: small); 20 or 100 junctions
  --camera PRESET    junction | district | frozen (default: junction)
  --look LOOK        light | dark (default: light)
  --screenshot PATH  save a .png at --at-tick and exit
  --at-tick T        capture tick, requires --screenshot (default: 1500)
  --help
Mouse: wheel zoom; left drag pan; right drag orbit
F: freeze the selection view; 1: junction; 2: district; N: light or dark";

const DEFAULT_CAPTURE_TICK: u64 = 1_500;
const MAX_CAPTURE_TICK: u64 = 50_000;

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
pub(super) struct CaptureRequest {
    pub path: PathBuf,
    pub tick: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct RunConfig {
    pub size: Size,
    pub camera: CameraPreset,
    pub is_dark: bool,
    pub capture: Option<CaptureRequest>,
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
    let mut is_dark = None;
    let mut path = None;
    let mut tick = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" if !help => help = true,
            "--size" if size.is_none() => {
                size = Some(match args.next().as_deref() {
                    Some("small") => Size::Small,
                    Some("large") => Size::Large,
                    _ => return Err("--size 只接受 small 或 large".into()),
                });
            }
            "--camera" if camera.is_none() => {
                camera = Some(match args.next().as_deref() {
                    Some("junction") => CameraPreset::Junction,
                    Some("district") => CameraPreset::District,
                    Some("frozen") => CameraPreset::Frozen,
                    _ => return Err("--camera 只接受 junction、district 或 frozen".into()),
                });
            }
            "--look" if is_dark.is_none() => {
                is_dark = Some(match args.next().as_deref() {
                    Some("light") => false,
                    Some("dark") => true,
                    _ => return Err("--look 只接受 light 或 dark".into()),
                });
            }
            "--screenshot" if path.is_none() => {
                let value = PathBuf::from(args.next().ok_or("--screenshot 缺少值")?);
                if value.extension().is_none_or(|extension| extension != "png") {
                    return Err("--screenshot 必须指向 .png 文件".into());
                }
                path = Some(value);
            }
            "--at-tick" if tick.is_none() => {
                let value = number(&arg, args.next())?;
                if value > MAX_CAPTURE_TICK {
                    return Err(format!("--at-tick 上限为 {MAX_CAPTURE_TICK}"));
                }
                tick = Some(value);
            }
            _ => return Err(format!("未知或重复参数：{arg}")),
        }
    }
    if tick.is_some() && path.is_none() {
        return Err("--at-tick 需要 --screenshot".into());
    }
    if help {
        return Ok(Cli::Help);
    }
    Ok(Cli::Run(RunConfig {
        size: size.unwrap_or_default(),
        camera: camera.unwrap_or_default(),
        is_dark: is_dark.unwrap_or_default(),
        capture: path.map(|path| CaptureRequest {
            path,
            tick: tick.unwrap_or(DEFAULT_CAPTURE_TICK),
        }),
    }))
}

fn number(flag: &str, value: Option<String>) -> Result<u64, String> {
    let value = value.ok_or_else(|| format!("{flag} 缺少值"))?;
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!("{flag} 必须是十进制非负整数"));
    }
    value.parse().map_err(|_| format!("{flag} 溢出"))
}
