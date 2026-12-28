//! 各示例共用的命令行选项：外观，以及在指定 Tick 出图。
// 各示例用其中一部分。
#![allow(dead_code)]

use std::path::PathBuf;

const MAX_CAPTURE_TICK: u64 = 50_000;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct CaptureRequest {
    pub path: PathBuf,
    pub tick: u64,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Options {
    pub is_dark: bool,
    pub capture: Option<CaptureRequest>,
}

/// 读到一半的共用选项。
#[derive(Default)]
pub(super) struct Reader {
    is_dark: Option<bool>,
    path: Option<PathBuf>,
    tick: Option<u64>,
}

impl Reader {
    /// 认得 `flag` 就读走它的值；不认得或重复时报错。
    pub fn read(
        &mut self,
        flag: &str,
        args: &mut impl Iterator<Item = String>,
    ) -> Result<(), String> {
        match flag {
            "--look" if self.is_dark.is_none() => {
                let looks = [("light", false), ("dark", true)];
                self.is_dark = Some(choice(flag, args.next(), &looks)?);
            }
            "--screenshot" if self.path.is_none() => {
                let path = PathBuf::from(args.next().ok_or("--screenshot 缺少值")?);
                if path.extension().is_none_or(|extension| extension != "png") {
                    return Err("--screenshot 必须指向 .png 文件".into());
                }
                self.path = Some(path);
            }
            "--at-tick" if self.tick.is_none() => {
                let tick = number(flag, args.next())?;
                if tick > MAX_CAPTURE_TICK {
                    return Err(format!("--at-tick 上限为 {MAX_CAPTURE_TICK}"));
                }
                self.tick = Some(tick);
            }
            _ => return Err(format!("未知或重复参数：{flag}")),
        }
        Ok(())
    }

    pub fn finish(self, default_tick: u64) -> Result<Options, String> {
        if self.tick.is_some() && self.path.is_none() {
            return Err("--at-tick 需要 --screenshot".into());
        }
        let tick = self.tick.unwrap_or(default_tick);
        Ok(Options {
            is_dark: self.is_dark.unwrap_or_default(),
            capture: self.path.map(|path| CaptureRequest { path, tick }),
        })
    }
}

/// 只有共用选项的示例用它读命令行；要看帮助时打印出来，返回 `None`。
pub(super) fn from_command_line(
    name: &str,
    keys: &str,
    default_tick: u64,
) -> Result<Option<Options>, String> {
    let options = parse(std::env::args().skip(1), default_tick)?;
    if options.is_none() {
        println!(
            "LaneFlow {name}
  --look LOOK        light | dark (default: light)
  --screenshot PATH  save a .png at --at-tick and exit
  --at-tick T        capture tick, requires --screenshot (default: {default_tick})
  --help
Mouse: wheel zoom; left drag pan; right drag orbit
{keys}"
        );
    }
    Ok(options)
}

pub(super) fn parse(
    args: impl IntoIterator<Item = String>,
    default_tick: u64,
) -> Result<Option<Options>, String> {
    let mut args = args.into_iter();
    let mut reader = Reader::default();
    let mut is_help = false;
    while let Some(arg) = args.next() {
        if arg == "--help" && !is_help {
            is_help = true;
        } else {
            reader.read(&arg, &mut args)?;
        }
    }
    let options = reader.finish(default_tick)?;
    Ok((!is_help).then_some(options))
}

/// 值必须是列出的几个名称之一。
pub(super) fn choice<T: Copy>(
    flag: &str,
    value: Option<String>,
    choices: &[(&str, T)],
) -> Result<T, String> {
    let value = value.unwrap_or_default();
    let found = choices.iter().find(|(name, _)| *name == value);
    found.map(|(_, choice)| *choice).ok_or_else(|| {
        let names: Vec<_> = choices.iter().map(|(name, _)| *name).collect();
        format!("{flag} 只接受 {}", names.join("、"))
    })
}

pub(super) fn number(flag: &str, value: Option<String>) -> Result<u64, String> {
    let value = value.ok_or_else(|| format!("{flag} 缺少值"))?;
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(format!("{flag} 必须是十进制非负整数"));
    }
    value.parse().map_err(|_| format!("{flag} 溢出"))
}
