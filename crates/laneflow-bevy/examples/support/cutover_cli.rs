use super::options::{Options, Reader, number};

pub(super) const HELP: &str = "LaneFlow revision_cutover
  --cutover-at-tick T  switch the road network once tick T is reached (repeatable)
  --look LOOK          light | dark (default: light)
  --screenshot PATH    save a .png at --at-tick and exit
  --at-tick T          capture tick, requires --screenshot (default: 1500)
  --record DIR         save numbered frames for a recording, see site/README.md
  --help
Mouse: wheel zoom; left drag pan; right drag orbit
C: switch the road network; 1: whole street; 2: follow a car; N: light or dark";

const DEFAULT_CAPTURE_TICK: u64 = 1_500;
const MAX_TICK: u64 = 50_000;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Cli {
    Help,
    Run {
        cutovers: Vec<u64>,
        options: Options,
    },
}

pub(super) fn parse(args: impl IntoIterator<Item = String>) -> Result<Cli, String> {
    let mut args = args.into_iter();
    let mut help = false;
    let mut cutovers = Vec::new();
    let mut options = Reader::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" if !help => help = true,
            "--cutover-at-tick" => {
                let tick = number(&arg, args.next())?;
                if tick > MAX_TICK {
                    return Err(format!("{arg} 上限为 {MAX_TICK}"));
                }
                cutovers.push(tick);
            }
            _ => options.read(&arg, &mut args)?,
        }
    }
    let options = options.finish(DEFAULT_CAPTURE_TICK)?;
    if help {
        return Ok(Cli::Help);
    }
    cutovers.sort_unstable();
    if cutovers.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err("--cutover-at-tick 不能重复同一 Tick".into());
    }
    Ok(Cli::Run { cutovers, options })
}
