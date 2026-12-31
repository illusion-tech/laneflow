//! 各示例共用的命令行选项：外观、在指定 Tick 出图，以及逐帧存图供录屏使用。
// 各示例用其中一部分。
#![allow(dead_code)]

use std::{
    fs, io,
    ops::Range,
    path::{Path, PathBuf},
};

const MAX_CAPTURE_TICK: u64 = 50_000;
/// 录屏每两拍存一张。
pub(super) const TICKS_PER_FRAME: u32 = 2;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct CaptureRequest {
    pub path: PathBuf,
    pub tick: u64,
}

/// 录屏时能按的键。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Key {
    C,
    F,
    One,
    Two,
    Three,
    F2,
    Tab,
}

const KEYS: [(&str, Key); 7] = [
    ("C", Key::C),
    ("F", Key::F),
    ("1", Key::One),
    ("2", Key::Two),
    ("3", Key::Three),
    ("F2", Key::F2),
    ("Tab", Key::Tab),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RecordRequest {
    pub directory: PathBuf,
    /// 从起点起每 [`TICKS_PER_FRAME`] 拍存一张，不含终点。
    pub ticks: Range<u64>,
    /// 在哪一拍按下哪个键，按先后排列；每一拍都存图，那一张就是按下之后的画面。
    pub presses: Vec<(u64, Key)>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Options {
    pub is_dark: bool,
    pub capture: Option<CaptureRequest>,
    pub record: Option<RecordRequest>,
}

/// 录屏的目录须是空的：上一次留下的画面若比这一次多，合成时会接在后面。
fn check_empty(directory: &Path) -> Result<(), String> {
    let is_empty = match fs::read_dir(directory) {
        Ok(mut entries) => entries.next().is_none(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => true,
        Err(error) => return Err(format!("读不到 {}：{error}", directory.display())),
    };
    if is_empty {
        return Ok(());
    }
    Err(format!(
        "{} 里已有文件，请给 --record 换一个新的目录",
        directory.display()
    ))
}

/// 读到一半的共用选项。
#[derive(Default)]
pub(super) struct Reader {
    is_dark: Option<bool>,
    path: Option<PathBuf>,
    tick: Option<u64>,
    directory: Option<PathBuf>,
    ticks: Option<Range<u64>>,
    presses: Vec<(u64, Key)>,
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
            "--record" if self.directory.is_none() => {
                self.directory = Some(args.next().ok_or("--record 缺少值")?.into());
            }
            "--ticks" if self.ticks.is_none() => {
                let value = args.next().unwrap_or_default();
                let (start, end) = value
                    .split_once("..")
                    .ok_or("--ticks 的写法是 起点..终点")?;
                let ticks = number(flag, Some(start.into()))?..number(flag, Some(end.into()))?;
                if ticks.is_empty() || ticks.end > MAX_CAPTURE_TICK {
                    return Err(format!("--ticks 须从小到大，且不超过 {MAX_CAPTURE_TICK}"));
                }
                self.ticks = Some(ticks);
            }
            "--press" => {
                let value = args.next().unwrap_or_default();
                let (tick, key) = value.split_once(':').ok_or("--press 的写法是 Tick:按键")?;
                let key = choice(flag, Some(key.into()), &KEYS)?;
                self.presses.push((number(flag, Some(tick.into()))?, key));
            }
            _ => return Err(format!("未知或重复参数：{flag}")),
        }
        Ok(())
    }

    pub fn finish(mut self, default_tick: u64) -> Result<Options, String> {
        if self.tick.is_some() && self.path.is_none() {
            return Err("--at-tick 需要 --screenshot".into());
        }
        let tick = self.tick.unwrap_or(default_tick);
        self.presses.sort_by_key(|(tick, _)| *tick);
        let record = match (self.directory, self.ticks) {
            (Some(directory), Some(ticks)) => {
                if let Some((tick, _)) = self.presses.iter().find(|(tick, _)| {
                    !ticks.contains(tick)
                        || !(tick - ticks.start).is_multiple_of(TICKS_PER_FRAME.into())
                }) {
                    return Err(format!(
                        "--press 的 {tick} 没有对应的画面：从 {} 起每 {TICKS_PER_FRAME} 拍存一张，到 {} 之前为止",
                        ticks.start, ticks.end
                    ));
                }
                check_empty(&directory)?;
                Some(RecordRequest {
                    directory,
                    ticks,
                    presses: self.presses,
                })
            }
            (None, None) if self.presses.is_empty() => None,
            _ => return Err("--record 与 --ticks 须同时给出，--press 只用于录屏".into()),
        };
        if record.is_some() && self.path.is_some() {
            return Err("--record 与 --screenshot 不能同时使用".into());
        }
        Ok(Options {
            is_dark: self.is_dark.unwrap_or_default(),
            capture: self.path.map(|path| CaptureRequest { path, tick }),
            record,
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
  --record DIR       save numbered frames for a recording, see site/README.md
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
