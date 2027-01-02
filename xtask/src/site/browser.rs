//! 在无界面 Chrome 中打开构建出的页面，确认演示、哈希核对、复制按钮、录屏、语言切换与 404 页面在页面
//! 自己的安全策略下可用。

use std::fs;
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// 已经发布、仍可回退到的旧首页的提交。它们没有换主题、就地换语言与首屏底部的控件，步数写在文字里。
/// 只对这里列出的提交省去这些核对；其他提交缺少其中任何一项都是错误。
const OLD_HOMES: [&str; 1] = ["acf0c3f7f68d65cb7748440f2d071caf0dcd17b2"];
/// 带锚点打开，使核对的图表位于屏幕内而自动运行。
const PAGES: [&str; 2] = ["/#same", "/zh/#same"];
/// 没有演示的页面，脚本只负责显示复制按钮。
const GUIDES: [&str; 2] = ["/get-started/", "/zh/get-started/"];
/// 示例页与它的译文。加入它之前发布的网站没有这一页，回退时不核对；此后的网站若缺少它，导航中的链接
/// 会报错。
const GALLERY: [(&str, &str); 2] = [
    ("/examples/", "/zh/examples/"),
    ("/zh/examples/", "/examples/"),
];
const GALLERY_FILE: &str = "examples/index.html";
/// 架构页、能力与限制页与它们的译文。加入它们之前发布的网站没有这几页，回退时不核对。
const REFERENCES: [(&str, &str); 4] = [
    ("/architecture/", "/zh/architecture/"),
    ("/zh/architecture/", "/architecture/"),
    ("/capabilities/", "/zh/capabilities/"),
    ("/zh/capabilities/", "/capabilities/"),
];
const REFERENCES_FILE: &str = "architecture/index.html";
/// 一段录屏，以及点了才下载它的链接。
const PLAYER: &str = "[data-part=\"player\"]";
const CLIP: &str = "[data-part=\"clip\"]";
/// 播放按钮，以及已经放进页面的各段录屏。
const TOGGLE: &str = "[data-part=\"toggle\"]";
const STAGE: &str = "[data-part=\"stage\"]";
const VIDEOS: &str = "[data-part=\"stage\"] video";
/// 示例页在手机上的可见部分：步骤排在画面下方，画面滚出屏幕后仍能点到。
const PHONE: (u32, u32) = (390, 720);
/// 每次滚动的距离与最多滚动的次数。手机上的画面高约 210，滚动四五次即离开屏幕。
const NUDGE: i32 = 60;
const NUDGES: usize = 12;
/// 录屏开头这么多字节，够浏览器读出时长，不够它显示后面的步骤。
const CLIP_HEAD: usize = 128 * 1_024;
/// 没有专门类型的文件，例如打包的车辆模型。
const BINARY: &str = "application/octet-stream";
/// 两种外观的录屏，文件名中的区别。
const LIGHT: &str = "-light.";
const DARK: &str = "-dark.";
/// 不存在的地址。
const MISSING: &str = "/missing/";
/// 切换语言的链接，以及每一页与它的译文。
const LANGUAGE: &str = "header a[hreflang]";
const TRANSLATIONS: [(&str, &str); 4] = [
    ("/", "/zh/"),
    ("/zh/", "/"),
    ("/get-started/", "/zh/get-started/"),
    ("/zh/get-started/", "/get-started/"),
];
/// 就地换语言后，与直接打开的译文比较文字的元素。不含演示的读数，它们不断变化。
const TRANSLATED_TEXT: [&str; 4] = ["title", "header", "h1", "footer"];
const NOT_FOUND: &str = "main.missing";
const COPY: &str = "[data-part=\"copy\"]";
const HERO: &str = "[data-demo=\"hero\"]";
const DIGEST_CHECK: &str = "[data-demo=\"check\"]";
/// 重放演示的结论，以及移走车辆与重放的按钮。加入它们之前发布的网站没有这些按钮，回退时不核对。
const VERDICT: &str = "[data-part=\"verdict\"]";
const REMOVE: &str = "[data-part=\"remove\"]";
const AGAIN: &str = "[data-part=\"again\"]";
const AGAIN_MARK: &str = "data-part=\"again\"";
/// 重放演示的时间轴、步数与标出建议移走的车的提示。
const SCRUB: &str = "[data-part=\"scrub\"]";
const COUNT: &str = "[data-part=\"count\"]";
const TIP: &str = "[data-part=\"tip\"]";
const TRACK: &str = "[data-part=\"track\"]";
/// 画面正在改变时带有的属性，与页面的玻璃同时加入。
const MOVING: &str = "data-moving";
/// 重放演示的画面，以及画面滚出去之后下方的控件仍然可见的矮窗口。
const BOARD: &str = ".board";
const CONTROLS_ONLY: (u32, u32) = (1100, 420);
/// 在时间轴上点按的位置，以离中点的距离占全长的比例计：先后移走两辆车的时刻，以及比较结论的时刻。
const EARLY: f64 = -0.33;
const MIDWAY: f64 = -0.16;
const LATE: f64 = -0.08;
/// 在时间轴上逐个像素向右寻找车辆消失之后的位置，最多试这么多次。
const TRIES: i32 = 12;
/// 重放演示每隔这么多步保存一次。
const STEPS_PER_SAVE: f64 = 4.0;
/// 两次读取步数的间隔，由此判断演示是否在推进。
const BETWEEN_READS: Duration = Duration::from_millis(400);
const PLAY: &str = "[data-part=\"play\"]";
/// 首屏底部的控件：三个视角、播放、车辆数与倍速。
const CONTROLS: [&str; 6] = [
    "[data-part=\"views\"] button:nth-child(1)",
    "[data-part=\"views\"] button:nth-child(2)",
    "[data-part=\"views\"] button:nth-child(3)",
    PLAY,
    "[data-part=\"vehicles\"]",
    "[data-part=\"rate\"]",
];
const PAUSED: &str = "data-paused";
/// 首屏三个视角的文字。
const COPIES: [&str; 3] = [
    "[data-part=\"model-copy\"]",
    "[data-part=\"street-copy\"]",
    "[data-part=\"plan-copy\"]",
];
/// 首页用到的两个脚本文件的名称开头：在页首同步载入的，与运行演示的。
const EARLY_SCRIPT: &str = "early-";
const HOME_SCRIPT: &str = "Home.astro";
/// 演示推进到的步数。旧首页写在控件旁的文字里。
const TICK: &str = "data-tick";
const PROGRESS: &str = "[data-part=\"progress\"]";
/// 首屏加载的进度，以及给键盘选车的按钮。加入进度条之前发布的网站没有它，回退时不核对。
const PROGRESS_MARK: &str = "role=\"progressbar\"";
const PERCENT: &str = "[data-part=\"percent\"]";
const NEXT: &str = "[data-part=\"next\"]";
/// 打包的车辆模型，文件名的开头。它与模拟模块一起下载，只占总大小的一成。
const VEHICLES: &str = "vehicles.";
/// 模拟模块下载完之后，进度至少达到的百分数。
const MOSTLY_LOADED: u64 = 50;
/// 换主题的按钮，选择保存在浏览器中，由 `<head>` 中的脚本在显示页面之前应用。
const THEME: &str = "[data-part=\"theme\"]";
const CHOSEN_THEME: &str = "data-theme";
/// WebDriver 中引用页面元素的键，由规范规定。
const ELEMENT: &str = "element-6066-11e4-a52e-4f735466cecf";
/// WebDriver 中的回车键。
const ENTER: &str = "\u{e007}";
const ESCAPE: &str = "\u{e00c}";
/// WebDriver 中的 Shift 键，单独按下不起作用。
const SHIFT: &str = "\u{e008}";
/// 超过页面高度的滚动距离：正数到底部，演示移出屏幕；负数回到顶部。
const WHOLE_PAGE: i32 = 20_000;
/// 默认窗口的高度随 Chrome 版本与平台变化。图表须完整显示，核对才会一直运行。
const WINDOW: (u32, u32) = (1280, 1200);
/// 核对时钟时用较小的窗口，在处理器上绘制得快一些，量出的可见时间更准。
const CLOCK_WINDOW: (u32, u32) = (500, 600);
/// 横放的手机、小屏手机，以及分屏后又窄又矮的窗口。这是页面可见部分的大小，不含浏览器自身的界面。
const SMALL_VIEWPORTS: [(u32, u32); 4] = [(740, 390), (375, 553), (500, 450), (375, 400)];
/// 窄屏上打开导航的按钮，以及导航与其中最后一个链接。加入菜单之前发布的网站没有按钮，回退时不核对。
const MENU: &str = "button[popovertarget=\"menu\"]";
const MENU_MARK: &str = "popovertarget=\"menu\"";
const MENU_LIST: &str = "#menu";
const MENU_END: &str = "#menu a:last-child";
/// 导航中的两个链接，后一个在示例页上盖着录屏。
const MENU_START: &str = "#menu a:first-child";
const MENU_MIDDLE: &str = "#menu a:nth-child(3)";
const BRAND: &str = ".brand";
/// 绘制玻璃的脚本的名称开头。加入玻璃之前发布的网站没有它，回退时不核对。
const GLASS_SCRIPT: &str = "glass.";
/// 绘制首屏街景的脚本，以及其中每帧调用的函数与只重画玻璃的函数。
const STREET_SCRIPT: &str = "view.";
const STREET_FRAME: &str = "frame";
const STREET_GLASS: &str = "redrawGlass";
/// 玻璃由着色器绘制、引力波经过页面，以及菜单的玻璃胀开的程度（site/src/optics/）。
const DRAWN: &str = "data-drawn";
const WAVING: &str = "data-waving";
const MENU_GLASS: &str = "data-live";
/// 菜单打开期间，按钮的玻璃抛了出去，按钮本身隐去。
const THROWN: &str = "data-thrown";
/// 导航的文字正由浮起来的透镜绘制，浏览器不再显示。
const LIFTED: &str = "data-lifted";
/// 首屏的街景准备到哪一步。没有加载到时由静态画面代替，向下滚动这么多，画面就在页首后面。
const STREET: &str = "data-street";
const PICTURE_BEHIND: i32 = 360;
/// 静态画面的文件名的开头，浅色与深色各一张。
const STILL: &str = "street-";
/// 窄屏上不显示的按钮，它所在的窗口，以及它隐去后的窗口。
const WIDE_ONLY: &str = ".side .repository";
const WIDE_ONLY_WINDOW: (u32, u32) = (1060, 610);
const NARROW_WINDOW: (u32, u32) = (740, 520);
/// 玻璃停下所需的时间。
const GLASS_RESTS: Duration = Duration::from_millis(1_500);
/// 换外观之前，等图片的时间不超过这么久（site/src/optics/wave.ts）。
const IMAGE_WAIT: Duration = Duration::from_millis(1_500);
/// 很矮的手机横放，菜单放不下全部链接；以及同一台平板竖放与横放，横放时导航回到页首。
const MENU_LOW: (u32, u32) = (640, 320);
const MENU_TALL: (u32, u32) = (768, 1024);
const MENU_WIDE: (u32, u32) = (1024, 768);
const STARTUP: Duration = Duration::from_secs(30);
/// 核对推进 6000 拍，通常在两秒内完成；负载较高的 CI 机器需要余量。
const DEADLINE: Duration = Duration::from_secs(90);
const POLL: Duration = Duration::from_millis(100);
/// 引力波没有出现时，隔这么久再换一次主题。
const RETRY: Duration = Duration::from_secs(5);
/// 演示一拍的时长。
const TICK_MS: u128 = 16;
/// 播放时，页面每推进这么多步才更新一次写出的步数；暂停时写出准确的步数。
const MARK_TICKS: u64 = 25;
/// 隐藏标签页与移出屏幕的时长。恢复一次用去的时间更长时，加长后重做。
const HIDDEN: Duration = Duration::from_secs(3);
const HIDDEN_ATTEMPTS: u32 = 4;
/// 恢复后留出的时间，让恢复后的第一帧发生。
const RESUMED: Duration = Duration::from_millis(100);

/// 核对 `dist` 中由 `commit` 构建的页面。
pub(super) fn check(dist: &Path, commit: &str) -> Result<(), String> {
    let is_old = OLD_HOMES.contains(&commit);
    let has_gallery = dist.join(GALLERY_FILE).is_file();
    let has_references = dist.join(REFERENCES_FILE).is_file();
    let mut pages = TRANSLATIONS.to_vec();
    if has_references {
        pages.extend(REFERENCES);
    }
    let home = if is_old {
        String::new()
    } else {
        fs::read_to_string(dist.join("index.html")).unwrap_or_default()
    };
    let has_glass = !is_old && has_script(dist, GLASS_SCRIPT)?;
    let has_progress = home.contains(PROGRESS_MARK);
    let has_again = home.contains(AGAIN_MARK);
    let has_menu = home.contains(MENU_MARK);

    let results = if is_old {
        // 旧首页不核对主题、玻璃与后续新增交互，拆成两个独立会话并行。
        thread::scope(|scope| {
            let first = scope.spawn(|| {
                run_session(dist, commit, |browser, shared, port, logs| {
                    PAGES
                        .iter()
                        .try_for_each(|page| check_page(browser, &shared.gate, port, page, logs))?;
                    check_clock(browser, logs)
                })
            });
            let second = scope.spawn(|| {
                run_session(dist, commit, |browser, shared, port, logs| {
                    GUIDES
                        .iter()
                        .try_for_each(|page| check_guide(browser, port, page, logs))?;
                    if has_gallery {
                        check_gallery(browser, &shared.clips, port, logs)?;
                    }
                    check_navigation(browser, &shared.gate, port, &pages, logs)?;
                    logs.push(
                        "这是已经发布的旧首页，不核对换主题、就地换语言、脚本缺失与控件的位置"
                            .to_owned(),
                    );
                    Ok(())
                })
            });
            vec![("首页核心", first.join()), ("静态页与导航", second.join())]
        })
    } else {
        // 按主题与状态隔离为三个独立会话并行，避免换主题残留的夜间模式拖慢首屏核对。
        thread::scope(|scope| {
            let home_core = scope.spawn(|| {
                run_session(dist, commit, |browser, shared, port, logs| {
                    PAGES
                        .iter()
                        .try_for_each(|page| check_page(browser, &shared.gate, port, page, logs))?;
                    check_clock(browser, logs)?;
                    check_live_language(browser, &shared.gate, port, logs)?;
                    check_controls(browser, &shared.gate, port, logs)
                })
            });
            let replay_and_street = scope.spawn(|| {
                run_session(dist, commit, |browser, shared, port, logs| {
                    if has_progress {
                        check_loading(browser, shared, port, logs)?;
                    }
                    if has_again {
                        check_operations(browser, port, has_glass, logs)?;
                    }
                    check_missing_scripts(browser, &shared.missing, port, logs)?;
                    if has_again {
                        check_low_window(browser, port, logs)?;
                    }
                    if has_glass {
                        check_idle_street(browser, port, logs)?;
                        // 上一项停在 `/#same`，先离开以便下面重新载入首页。
                        browser.open("about:blank")?;
                        check_fallback(browser, shared, port, logs)?;
                    }
                    Ok(())
                })
            });
            let static_and_media = scope.spawn(|| {
                run_session(dist, commit, |browser, shared, port, logs| {
                    GUIDES
                        .iter()
                        .try_for_each(|page| check_guide(browser, port, page, logs))?;
                    if has_gallery {
                        check_gallery(browser, &shared.clips, port, logs)?;
                    }
                    check_navigation(browser, &shared.gate, port, &pages, logs)?;
                    check_theme(browser, port, logs)?;
                    if has_menu {
                        check_menu(browser, port, logs)?;
                    }
                    if has_glass {
                        check_glass(browser, port, logs)?;
                        check_menu_glass(browser, port, logs)?;
                        check_idle_glass(browser, port, logs)?;
                        check_lens(browser, port, logs)?;
                        if has_gallery {
                            check_player_language(browser, port, logs)?;
                        }
                    }
                    if has_gallery {
                        check_player(browser, &shared.gate, port, logs)?;
                        check_handover(browser, shared, port, logs)?;
                        if has_glass {
                            check_live_glass(browser, port, logs)?;
                        }
                    }
                    Ok(())
                })
            });
            vec![
                ("首页核心", home_core.join()),
                ("重放与街景降级", replay_and_street.join()),
                ("静态页与录屏", static_and_media.join()),
            ]
        })
    };

    let mut errors = Vec::new();
    for (name, outcome) in results {
        match outcome {
            Ok((logs, result)) => {
                for line in logs {
                    println!("{line}");
                }
                if let Err(error) = result {
                    errors.push(format!("[{name}] {error}"));
                }
            }
            Err(_) => errors.push(format!("[{name}] 核对线程异常终止")),
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("\n"))
    }
}

/// 在独立的静态服务与无头 Chrome 会话中运行一组核对，结束时始终关闭会话。
fn run_session(
    dist: &Path,
    commit: &str,
    work: impl FnOnce(&Browser<'_>, &Shared, u16, &mut Vec<String>) -> Result<(), String>,
) -> (Vec<String>, Result<(), String>) {
    let mut logs = Vec::new();
    let shared = Arc::new(Shared::default());
    let port = match serve(dist.to_owned(), &shared) {
        Ok(port) => port,
        Err(error) => return (logs, Err(format!("无法提供网站文件: {error}"))),
    };
    let driver = match Driver::start() {
        Ok(driver) => driver,
        Err(error) => return (logs, Err(error)),
    };
    let (width, height) = WINDOW;
    let window = format!("--window-size={width},{height}");
    // 首页的画面需要 WebGL。核对环境没有显卡，由 SwiftShader 在处理器上绘制，因此把像素减少到四分之一；
    // 页面的排版不变。
    let options = json!({ "args": [
        "--headless=new", "--disable-gpu", "--enable-unsafe-swiftshader",
        "--force-device-scale-factor=0.5", "--no-sandbox", window,
    ]});
    let created = match driver.request(
        "POST",
        "/session",
        &json!({ "capabilities": { "alwaysMatch": {
            "browserName": "chrome",
            "goog:chromeOptions": options,
            "goog:loggingPrefs": { "browser": "ALL" },
        }}}),
    ) {
        Ok(created) => created,
        Err(error) => return (logs, Err(error)),
    };
    let id = match created["sessionId"].as_str() {
        Some(id) => id,
        None => return (logs, Err(format!("ChromeDriver 没有返回会话: {created}"))),
    };
    let browser = Browser {
        driver: &driver,
        session: format!("/session/{id}"),
        is_old: OLD_HOMES.contains(&commit),
    };
    let result = work(&browser, &shared, port, &mut logs);
    // 关闭会话才会结束浏览器进程。
    let closed = browser.command("DELETE", "", &json!({}));
    (logs, result.and(closed.map(|_| ())))
}

fn check_page(
    browser: &Browser<'_>,
    gate: &Mutex<()>,
    port: u16,
    page: &str,
    logs: &mut Vec<String>,
) -> Result<(), String> {
    let url = format!("http://127.0.0.1:{port}{page}");
    // 演示下载完之前的位置。控件出现时推开下方内容，会让访客失去正在看的位置，也会把图表推出
    // 屏幕，使核对停下。
    let held = gate.lock().map_err(|error| error.to_string())?;
    browser.open(&url)?;
    let hero = browser.find(HERO)?;
    let digest_check = browser.find(DIGEST_CHECK)?;
    let before = (browser.state(&hero)?, browser.top(&digest_check)?);
    drop(held);

    let start = Instant::now();
    let states = loop {
        let states = [browser.state(&hero)?, browser.state(&digest_check)?];
        let settled = ["match", "mismatch", "failed"].contains(&states[1].as_str());
        if settled || start.elapsed() > DEADLINE {
            break states;
        }
        thread::sleep(POLL);
    };
    let errors = browser.errors()?;
    if states != ["live", "match"] || !errors.is_empty() {
        return Err(format!(
            "`{page}` 的演示状态应为 [\"live\", \"match\"]，实际为 {states:?}\n{errors}"
        ));
    }
    let after = ("still".to_owned(), browser.top(&digest_check)?);
    if before != after {
        return Err(format!(
            "`{page}` 的演示加载完成后推开了下方内容：核对区域加载前为 {before:?}，加载后为 {after:?}"
        ));
    }
    logs.push(format!(
        "`{page}`：演示正在播放，浏览器与原生程序的哈希一致"
    ));
    Ok(())
}

fn check_guide(
    browser: &Browser<'_>,
    port: u16,
    page: &str,
    logs: &mut Vec<String>,
) -> Result<(), String> {
    let url = format!("http://127.0.0.1:{port}{page}");
    browser.open(&url)?;
    let copy = browser.find(COPY)?;
    let shown = browser.command("GET", &format!("{copy}/displayed"), &json!({}))?;
    let errors = browser.errors()?;
    if shown != true || !errors.is_empty() {
        return Err(format!(
            "`{page}` 的复制按钮应当显示，实际为 {shown}\n{errors}"
        ));
    }
    logs.push(format!("`{page}`：复制按钮已显示，没有脚本错误"));
    Ok(())
}

/// 示例页的录屏点了才下载，并能在页面的安全策略下播放（docs/design/website.md §5.5）。
fn check_gallery(
    browser: &Browser<'_>,
    clips: &AtomicU32,
    port: u16,
    logs: &mut Vec<String>,
) -> Result<(), String> {
    for (page, translated) in GALLERY {
        // 上一页播放时可能不止请求一次。
        clips.store(0, Ordering::Relaxed);
        check_guide(browser, port, page, logs)?;
        let player = browser.find(PLAYER)?;
        let early = clips.load(Ordering::Relaxed);
        browser.press(&browser.find(CLIP)?)?;
        let is_playing = wait_until(|| Ok(browser.state(&player)? == "playing"))?;
        let errors = browser.errors()?;
        if early != 0 || !is_playing || !errors.is_empty() {
            return Err(format!(
                "`{page}` 的录屏应在点击后才下载并播放：点击前下载了 {early} 次，点击后状态为 {}\n{errors}",
                browser.state(&player)?
            ));
        }
        browser.click(&browser.find(LANGUAGE)?)?;
        let expected = format!("http://127.0.0.1:{port}{translated}");
        if !wait_until(|| Ok(browser.address()? == expected))? {
            return Err(format!("从 `{page}` 切换语言没有到达 `{translated}`"));
        }
        logs.push(format!("`{page}`：录屏在点击后下载并播放"));
    }
    Ok(())
}

/// 录屏没有下载完时，访客最后的选择须保留；画面不在屏幕上时不播放。
fn check_player(
    browser: &Browser<'_>,
    gate: &Mutex<()>,
    port: u16,
    logs: &mut Vec<String>,
) -> Result<(), String> {
    let hold = || gate.lock().map_err(|error| error.to_string());
    browser.show_in(PHONE)?;
    browser.open(&format!("http://127.0.0.1:{port}{}", GALLERY[0].0))?;
    let player = browser.find(PLAYER)?;
    let step = |number| browser.find(&format!("{PLAYER} li:nth-child({number}) button"));
    let (second, third) = (step(2)?, step(3)?);
    let is = |state: &str| wait_until(|| Ok(browser.state(&player)? == state));

    let held = hold()?;
    browser.press(&second)?;
    browser.press(&third)?;
    drop(held);
    let start = browser.attribute(&third, "data-at")?.unwrap_or_default();
    let is_playing = is("playing")?;
    let clips = browser.clips()?;
    let is_chosen =
        matches!(clips.as_slice(), [(_, at)] if start.parse().is_ok_and(|start: f64| *at >= start));
    if !is_playing || !is_chosen {
        return Err(format!(
            "录屏下载期间先后选了第 2、3 步，应从 {start} 秒开始播放，实际为 {clips:?}"
        ));
    }

    browser.press(&browser.find(TOGGLE)?)?;
    if !is("paused")? {
        return Err("录屏没有按播放按钮暂停".to_owned());
    }
    let paused = browser.clips()?;
    let theme = browser.find(THEME)?;
    // 先连按两次，第二次时页面还在等图片，没有换过去；再按一次，等新的一段开始下载后换回。
    for times in [2, 1] {
        let held = hold()?;
        browser.tap(&theme, 0.0, times)?;
        let mut is_loading = true;
        if times == 1 {
            is_loading = wait_until(|| Ok(browser.clips()?.len() == 2))?;
            browser.tap(&theme, 0.0, 1)?;
        }
        drop(held);
        thread::sleep(IMAGE_WAIT);
        if !is_loading || !wait_until(|| Ok(browser.clips()? == paused))? {
            let clips = browser.clips()?;
            return Err(format!(
                "录屏暂停时换外观，没有下载完又换回，应停在原处 {paused:?}，实际为 {clips:?}"
            ));
        }
    }
    // 换两次，最后回到原来的外观，不影响之后的核对。
    for _ in 0..2 {
        let before = browser.clips()?;
        browser.press(&theme)?;
        let is_swapped = wait_until(|| {
            let clips = browser.clips()?;
            Ok(matches!((clips.as_slice(), before.as_slice()),
                ([(clip, at)], [(old, from)]) if clip != old && (at - from).abs() < 0.05))
        })?;
        if !is_swapped {
            let clips = browser.clips()?;
            return Err(format!(
                "录屏暂停时换外观，应换成另一段并停在原处 {before:?}，实际为 {clips:?}"
            ));
        }
    }

    // 不在屏幕上的画面不会因为滚动而暂停，所以第二次能暂停，说明选步骤时画面滚了回来。
    // 第 3 步离结尾只有几秒，滚动期间可能放完，这里用第 2 步。
    for start in ["从选中的步骤播放", "在画面离开屏幕后先滚回画面再播放"] {
        browser.press(&second)?;
        if !is("playing")? || !browser.scroll_until_paused(&player)? {
            return Err(format!(
                "录屏应{start}，并在画面再次滚出屏幕时暂停，实际为 {:?}",
                browser.clips()?
            ));
        }
    }
    logs.push(
        "录屏保留下载期间的选择与换外观前的位置，画面离开屏幕即暂停，选步骤时滚回来再播放"
            .to_owned(),
    );
    Ok(())
}

/// 播放中换外观，新的一段先读出时长、后收到画面。等待期间原来的一段继续放，接替时须对上它此刻的位置与状态。
fn check_handover(
    browser: &Browser<'_>,
    shared: &Shared,
    port: u16,
    logs: &mut Vec<String>,
) -> Result<(), String> {
    let last = format!("{PLAYER} li:last-child button");
    // 换外观的按钮与录屏须同时在屏幕上，否则点按钮时画面滚走，录屏随即暂停。
    browser.show_in(WINDOW)?;
    let mut end = 0.0;
    for state in ["playing", "paused", "ended"] {
        let player = browser.play_first_clip(port)?;
        shared.change_theme(browser)?;
        if state == "ended" {
            // 最后一步离结尾最近，不用等很久就放完。换外观之后再选，核对环境慢时也不会先放完。
            browser.press(&browser.find(&last)?)?;
        }
        let mut apart = None;
        let is_apart = wait_until(|| {
            let clips = browser.clips()?;
            let is_apart = matches!(clips.as_slice(), [(_, old), (_, new)] if old - new > 1.0);
            // 同时记下状态。核对环境太慢时，原来的一段可能在这之前已经放完。
            apart = Some((browser.state(&player)?, clips));
            Ok(is_apart)
        })?;
        if state == "paused" {
            browser.press(&browser.find(TOGGLE)?)?;
        }
        if !is_apart || !wait_until(|| Ok(browser.state(&player)? == state))? {
            return Err(format!(
                "换外观后画面没有到，原来的一段应继续放，直到 {state}；两段刚刚相差一秒时为 {apart:?}，\
                 最后为 {} {:?}",
                browser.state(&player)?,
                browser.clips()?
            ));
        }
        let before = browser.clips()?;
        let after = shared.hand_over(browser)?;
        let from = before.first().map_or(f64::NAN, |(_, at)| *at);
        let is_aligned = match state {
            "playing" => after >= from,
            _ => (after - from).abs() < 0.05,
        };
        if !is_aligned || browser.state(&player)? != state {
            return Err(format!(
                "换外观的画面到得晚，接替时应对上原来的一段 {before:?}，状态为 {state}，实际在 {after} 秒"
            ));
        }
        end = from;
    }
    check_replay(browser)?;

    // 让最后一步离结尾 0.04 秒，比播放器接替时容许的误差略短：原来的一段放完时，新的一段还没有到结尾。
    let start = browser.attribute(&browser.find(&last)?, "data-at")?;
    let step = |at: &str| format!("data-at=\"{at}\"");
    *shared.edit.lock().map_err(|error| error.to_string())? = Some([
        step(&start.unwrap_or_default()),
        step(&format!("{:.2}", end - 0.04)),
    ]);
    let player = browser.play_first_clip(port)?;
    shared.change_theme(browser)?;
    browser.press(&browser.find(&last)?)?;
    if !wait_until(|| Ok(browser.state(&player)? == "ended"))? {
        return Err("录屏没有从离结尾很近的位置放完".to_owned());
    }
    shared.hand_over(browser)?;
    check_replay(browser)?;
    *shared.edit.lock().map_err(|error| error.to_string())? = None;
    logs.push("录屏播放中换外观，画面到得晚时仍接着原来的位置，暂停与放完的状态不变".to_owned());
    Ok(())
}

/// 放完的录屏按一次播放就从头开始。
fn check_replay(browser: &Browser<'_>) -> Result<(), String> {
    let player = browser.find(PLAYER)?;
    browser.press(&browser.find(TOGGLE)?)?;
    let is_playing = wait_until(|| Ok(browser.state(&player)? == "playing"))?;
    let clips = browser.clips()?;
    // 放完之前的位置都在第 8 秒之后。留出几秒，核对环境慢也不会误判。
    if is_playing && matches!(clips.as_slice(), [(_, at)] if *at < 5.0) {
        return Ok(());
    }
    Err(format!(
        "录屏放完后换外观，再按播放应从头开始，实际为 {clips:?}"
    ))
}

/// 首页的一个脚本文件没有下载到时，文字仍须可读。
fn check_missing_scripts(
    browser: &Browser<'_>,
    missing: &Mutex<Option<&'static str>>,
    port: u16,
    logs: &mut Vec<String>,
) -> Result<(), String> {
    // 缺脚本核对不依赖窗口尺寸，使用小窗口减少软件渲染开销。
    browser.show_in(CLOCK_WINDOW)?;
    let open_without = |script| -> Result<String, String> {
        *missing.lock().map_err(|error| error.to_string())? = Some(script);
        browser.open(&format!("http://127.0.0.1:{port}/"))?;
        browser.find(HERO)
    };
    let hero = open_without(EARLY_SCRIPT)?;
    if !wait_until(|| Ok(browser.state(&hero)? == "live"))? {
        return Err("页首的脚本没有下载到时，演示没有开始播放".to_owned());
    }
    // 画面没有显示时，只有它能带出的后两段文字也看不到。
    let play = browser.find(PLAY)?;
    if !browser.is_displayed(&play)? {
        return Err("页首的脚本没有下载到时，演示在播放，控件却没有显示".to_owned());
    }
    confirm_missing(browser, EARLY_SCRIPT)?;
    let hero = open_without(HOME_SCRIPT)?;
    let play = browser.find(PLAY)?;
    if browser.state(&hero)? != "still" || browser.is_displayed(&play)? {
        return Err("首页的脚本没有下载到时，应显示静态画面，不显示控件".to_owned());
    }
    for name in COPIES {
        let copy = browser.find(name)?;
        let opacity = browser.command("GET", &format!("{copy}/css/opacity"), &json!({}))?;
        if opacity != "1" || !browser.is_displayed(&copy)? {
            return Err(format!("首页的脚本没有下载到时，文字 `{name}` 没有显示"));
        }
    }
    confirm_missing(browser, HOME_SCRIPT)?;
    *missing.lock().map_err(|error| error.to_string())? = None;
    logs.push("页首的脚本或首页的脚本没有下载到时，文字仍可阅读".to_owned());
    Ok(())
}

/// 确认浏览器请求过这个脚本并得到 404。文件改名后不再被挡下，上面的核对会失去意义。
fn confirm_missing(browser: &Browser<'_>, script: &str) -> Result<(), String> {
    let errors = browser.errors()?;
    if errors.contains(script) && errors.contains("404") {
        return Ok(());
    }
    Err(format!("没有挡下名称以 `{script}` 开头的脚本: {errors}"))
}

/// 首屏与核对共用一次下载。核对的图表在屏幕上时由它先开始下载，首屏的进度也要计入它收到的部分。车流出现
/// 之前，给键盘选车的按钮不能获得焦点。
fn check_loading(
    browser: &Browser<'_>,
    shared: &Shared,
    port: u16,
    logs: &mut Vec<String>,
) -> Result<(), String> {
    let hold = |file| -> Result<(), String> {
        *shared.late.lock().map_err(|error| error.to_string())? = file;
        Ok(())
    };
    hold(Some(VEHICLES))?;
    // 图表须完整显示，核对才会运行。
    browser.resize(WINDOW)?;
    browser.open(&format!("http://127.0.0.1:{port}{}", PAGES[0]))?;
    let [hero, digest_check] = [browser.find(HERO)?, browser.find(DIGEST_CHECK)?];
    let [percent, next] = [browser.find(PERCENT)?, browser.find(NEXT)?];
    let is_checked = wait_until(|| Ok(browser.state(&digest_check)? == "match"))?;
    let read = || {
        browser
            .text(&percent)
            .map(|text| first_number(&text).unwrap_or(0))
    };
    let is_counted = wait_until(|| Ok(read()? >= MOSTLY_LOADED))?;
    let (loaded, was_ready) = (read()?, browser.is_enabled(&next)?);
    hold(None)?;
    browser.resize(CLOCK_WINDOW)?;
    let is_live = wait_until(|| Ok(browser.state(&hero)? == "live"))?;
    let is_ready = browser.is_enabled(&next)?;
    let errors = browser.errors()?;
    if !(is_checked && is_counted && !was_ready && is_live && is_ready && errors.is_empty()) {
        return Err(format!(
            "由核对先下载模拟模块时：核对完成为 {is_checked}，进度为 {loaded}%（至少应为 {MOSTLY_LOADED}%），\
             选车按钮可用为 {was_ready}；车流出现为 {is_live}，选车按钮可用为 {is_ready}\n{errors}"
        ));
    }
    logs.push(
        "由核对先下载模拟模块时，首屏的进度计入已经收到的部分，车流出现之后才能选车".to_owned(),
    );
    Ok(())
}

/// 重放演示中的操作：画面回到起点之后才能移走车辆；停在过去时，点按已经移走的车不影响后来的操作，移走其他
/// 车辆则从那一刻重新推进。结果栏的玻璃只在播放时重画，暂停之后，不论提示显示还是隐去都应停下。
fn check_operations(
    browser: &Browser<'_>,
    port: u16,
    has_glass: bool,
    logs: &mut Vec<String>,
) -> Result<(), String> {
    browser.resize(WINDOW)?;
    browser.open(&format!("http://127.0.0.1:{port}{}", PAGES[1]))?;
    let find = |part: &str| browser.find(&format!("{DIGEST_CHECK} {part}"));
    let [verdict, remove, again] = [find(VERDICT)?, find(REMOVE)?, find(AGAIN)?];
    let [play, scrub, count] = [find(PLAY)?, find(SCRUB)?, find(COUNT)?];
    let [tip, track] = [find(TIP)?, find(TRACK)?];
    let can = |button: &str| {
        browser
            .attribute(button, "aria-disabled")
            .map(|value| value.as_deref() == Some("false"))
    };
    let read = || {
        browser
            .attribute(&verdict, "data-verdict")
            .map(Option::unwrap_or_default)
    };
    let width = browser.rect(&scrub)?["width"].as_f64().unwrap_or(0.0);
    // 重新推进期间不接受操作，完成之后才点按。
    let tap = |element: &str, right: f64| -> Result<(), String> {
        if !wait_until(|| can(&remove))? {
            return Err("重放演示没有恢复，不能继续操作".to_owned());
        }
        browser.tap(element, right, 1)
    };
    // 滑块立即到位，画面随后才追上。绘制停顿时步数也会暂时不变，不能由此认为画面已经停稳。
    let has_arrived = || {
        if has_glass {
            return Ok(!browser.has(&track, MOVING)?);
        }
        // 更早的页面没有这一标记，比较显示的步数与滑块指向的一步。
        let shown = browser.text(&count)?;
        let shown: String = shown.chars().filter(char::is_ascii_digit).collect();
        let wanted = (browser.value(&scrub)? * STEPS_PER_SAVE).round();
        Ok::<_, String>(shown == wanted.to_string())
    };
    // 每次点按时间轴上相同的位置，停在相同的一步。返回显示的步数。
    let seek = |share: f64, right: f64| -> Result<String, String> {
        tap(&scrub, width * share + right)?;
        let is_settled = wait_until(|| {
            let is_paused = browser.attribute(&play, "aria-pressed")?.as_deref() == Some("false");
            Ok(is_paused && has_arrived()?)
        })?;
        if !is_settled {
            return Err("重放演示暂停后，画面没有停在时间轴上点按的时刻".to_owned());
        }
        browser.text(&count)
    };
    // 移走车辆之后会继续播放，因此再暂停。
    let take = || tap(&remove, 0.0).and_then(|()| tap(&play, 0.0));

    if !wait_until(|| can(&remove))? {
        return Err("重放演示没有开始，不能移走车辆".to_owned());
    }
    browser.press(&play)?;
    seek(EARLY, 0.0)?;
    if !wait_until(|| Ok(browser.attribute(&tip, "data-shown")?.is_some()))? {
        return Err("重放演示没有标出建议移走的车".to_owned());
    }
    if has_glass {
        confirm_idle_glass(browser, "重放演示暂停、提示显示时")?;
    }
    // 移走车辆记在下一次保存，再下一次保存中才没有它。滑块的数值是第几次保存。
    let gone = browser.value(&scrub)?.ceil() + 1.0;
    take()?;
    if has_glass {
        confirm_idle_glass(browser, "重放演示移车后暂停、提示隐去后")?;
    }
    seek(MIDWAY, 0.0)?;
    take()?;
    let end = seek(LATE, 0.0)?;
    let removed = read()?;

    tap(&again, 0.0)?;
    let start = Instant::now();
    while !can(&remove)? && start.elapsed() < DEADLINE {}
    let (is_ready, shown) = (can(&remove)?, read()?);
    if removed == "same" || !is_ready || shown == "busy" {
        return Err(format!(
            "移走两辆车后应有车辆偏离，结论为 {removed}；重放时画面回到起点之后才能再移走车辆，\
             可以移走为 {is_ready}，结论为 {shown}"
        ));
    }
    if has_glass && browser.glass_calls()? == 0 {
        return Err("重放演示恢复播放后，结果栏的玻璃没有随画面重画".to_owned());
    }

    tap(&play, 0.0)?;
    // 从移走它的那一刻起，逐个像素向右试到它消失之后。移走过一辆车之后不再提示，提示留在那辆车的位置上，也
    // 不挡住点按。
    let mut reached = f64::NAN;
    for right in 0..TRIES {
        // 滑块已经在指针下面时，按下的是滑块，时间轴不动，因此先移到别处。
        seek(MIDWAY, 0.0)?;
        seek(EARLY, f64::from(right))?;
        reached = browser.value(&scrub)?;
        tap(&tip, 0.0)?;
        if !wait_until(|| can(&remove))?
            || browser.attribute(&play, "aria-pressed")?.as_deref() == Some("true")
        {
            return Err(format!(
                "停在过去的第 {reached} 次保存时，点按已经移走的车使演示重新推进"
            ));
        }
        if reached >= gone {
            break;
        }
    }
    let is_past = reached >= gone;
    if !is_past {
        return Err(format!(
            "时间轴应移到车辆消失之后，即第 {gone} 次保存，实际只到第 {reached} 次"
        ));
    }
    let kept = (seek(LATE, 0.0)?, read()?);
    seek(EARLY, 0.0)?;
    take()?;
    let changed = (seek(LATE, 0.0)?, read()?);
    let errors = browser.errors()?;
    let is_kept = kept == (end.clone(), "same".to_owned());
    if !is_kept || changed.0 != end || changed.1 == "same" || !errors.is_empty() {
        return Err(format!(
            "停在过去时，点按已经移走的车之后{end}的结论应为 same，实际为 {kept:?}；移走其他车辆之后应有车辆\
             偏离，实际为 {changed:?}\n{errors}"
        ));
    }
    logs.push("重放演示回到起点之后才接受操作，在过去点按已经移走的车不影响后来的操作".to_owned());
    Ok(())
}

/// 录屏暂停时就地换语言，播放按钮的名称由脚本写入，也要随之更换。
fn check_player_language(
    browser: &Browser<'_>,
    port: u16,
    logs: &mut Vec<String>,
) -> Result<(), String> {
    browser.show_in(WINDOW)?;
    let player = browser.play_first_clip(port)?;
    let toggle = browser.find(TOGGLE)?;
    browser.press(&toggle)?;
    let is_paused = wait_until(|| Ok(browser.state(&player)? == "paused"))?;
    let name = || browser.attribute(&toggle, "aria-label");
    let before = name()?;
    browser.click(&browser.find(LANGUAGE)?)?;
    let is_renamed = wait_until(|| Ok(name()? != before))?;
    let (after, state, errors) = (name()?, browser.state(&player)?, browser.errors()?);
    if !is_paused
        || !is_renamed
        || after != browser.attribute(&toggle, "data-resume")?
        || state != "paused"
        || !errors.is_empty()
    {
        return Err(format!(
            "录屏暂停时换语言，播放按钮的名称应随之更换，录屏仍然暂停：名称由 {before:?} 变为 {after:?}，\
             状态为 {state}\n{errors}"
        ));
    }
    logs.push("录屏暂停时就地换语言，播放按钮的名称随之更换".to_owned());
    Ok(())
}

/// 画面滚出窗口、下方的控件仍然可见时，重放照常推进；整块演示都离开窗口之后才停下。
fn check_low_window(
    browser: &Browser<'_>,
    port: u16,
    logs: &mut Vec<String>,
) -> Result<(), String> {
    browser.show_in(CONTROLS_ONLY)?;
    // 上一项核对留下的是 `/`，只差锚点时不会重新载入，因此打开另一种语言的页面。
    browser.open(&format!("http://127.0.0.1:{port}{}", PAGES[1]))?;
    let find = |part: &str| browser.find(&format!("{DIGEST_CHECK} {part}"));
    let [board, remove, again, count] = [find(BOARD)?, find(REMOVE)?, find(AGAIN)?, find(COUNT)?];
    let can_remove = || {
        browser
            .attribute(&remove, "aria-disabled")
            .map(|value| value.as_deref() == Some("false"))
    };
    let is_moving = || {
        let shown = browser.text(&count)?;
        thread::sleep(BETWEEN_READS);
        Ok::<_, String>(browser.text(&count)? != shown)
    };

    // 矮窗口中，按锚点打开时演示还在窗口下方，焦点移到按钮上才滚动到它。
    let is_shown = wait_until(|| browser.is_displayed(&remove))?;
    browser.focus(&remove)?;
    if !is_shown || !wait_until(can_remove)? {
        return Err("矮窗口中重放演示没有开始，不能移走车辆".to_owned());
    }
    browser.press(&remove)?;
    // 滚动到画面与按钮之间。`press` 会把按钮滚动到窗口中间，画面随之露出，因此先移过焦点，滚动之后只按
    // 回车键。
    browser.focus(&again)?;
    let picture = browser.rect(&board)?;
    let bottom = side(&picture, "y") + side(&picture, "height");
    let top = side(&browser.rect(&again)?, "y");
    browser.scroll(-WHOLE_PAGE)?;
    browser.scroll(f64::midpoint(bottom, top) as i32)?;
    browser.strike()?;
    let is_back = wait_until(can_remove)?;
    let is_replaying = wait_until(is_moving)?;
    browser.scroll(WHOLE_PAGE)?;
    thread::sleep(BETWEEN_READS);
    let is_still = !is_moving()?;
    let is_below = bottom < top;
    if !is_below || !is_back || !is_replaying || !is_still {
        return Err(format!(
            "页面可见部分为 {CONTROLS_ONLY:?} 时，重放按钮（{top}）应在画面（到 {bottom}）下方；画面滚出窗口后，\
             重放应回到起点（{is_back}）并继续推进（{is_replaying}）；整块演示离开窗口后应停下（{is_still}）"
        ));
    }
    logs.push("重放演示的画面滚出窗口后，用下方的控件仍可以重放".to_owned());
    Ok(())
}

/// 首屏停留在窗口中，控件若落在窗口之外，访客滚动也看不到它们。
fn check_controls(
    browser: &Browser<'_>,
    gate: &Mutex<()>,
    port: u16,
    logs: &mut Vec<String>,
) -> Result<(), String> {
    // 直接在首个小视口下打开页面，避免先按默认大窗口编译并绘制首屏。
    browser.show_in(SMALL_VIEWPORTS[0])?;
    // 画面播放时每个命令都要等一帧，因此在取到演示之前先找出各控件。
    let held = gate.lock().map_err(|error| error.to_string())?;
    browser.open(&format!("http://127.0.0.1:{port}/"))?;
    let hero = browser.find(HERO)?;
    let controls = CONTROLS
        .iter()
        .map(|control| Ok((*control, browser.find(control)?)))
        .collect::<Result<Vec<_>, String>>()?;
    let play = browser.find(PLAY)?;
    drop(held);
    if !wait_until(|| Ok(browser.state(&hero)? == "live"))? {
        return Err("首页的演示没有开始播放".to_owned());
    }
    for (index, viewport) in SMALL_VIEWPORTS.iter().copied().enumerate() {
        if index > 0 {
            browser.show_in(viewport)?;
        }
        let check_rects = || -> Result<(), String> {
            for (name, control) in &controls {
                let rect = browser.rect(control)?;
                if !is_inside(&rect, viewport) {
                    return Err(format!(
                        "页面可见部分为 {viewport:?} 时，控件 `{name}` 应在其中，实际位于 {rect}"
                    ));
                }
            }
            Ok(())
        };
        let toggle_play = || -> Result<(), String> {
            // 控件被其他元素盖住时，点击命令报错。
            let was_paused = browser.attribute(&play, PAUSED)?.is_some();
            browser.click(&play).map_err(|error| {
                format!("页面可见部分为 {viewport:?} 时，不能点击播放按钮: {error}")
            })?;
            if browser.attribute(&play, PAUSED)?.is_some() == was_paused {
                return Err(format!(
                    "页面可见部分为 {viewport:?} 时，点击播放按钮没有作用"
                ));
            }
            Ok(())
        };
        // 偶数视口进入时正在播放，先暂停再量位置；奇数视口进入时已暂停，先量位置再恢复播放。
        if index % 2 == 0 {
            toggle_play()?;
            check_rects()?;
        } else {
            check_rects()?;
            toggle_play()?;
        }
    }
    logs.push("手机横放、小屏手机与分屏的窗口中，首屏的控件都在窗口内，可以操作".to_owned());
    Ok(())
}

/// 窄屏的菜单：窗口很矮时也能到达最后一个链接；打开后转到宽屏，导航回到页首，不盖住标志。
fn check_menu(browser: &Browser<'_>, port: u16, logs: &mut Vec<String>) -> Result<(), String> {
    let page = format!("http://127.0.0.1:{port}{}", GUIDES[0]);
    browser.show_in(MENU_LOW)?;
    browser.open(&page)?;
    browser.click(&browser.find(MENU)?)?;
    let end = browser.find(MENU_END)?;
    browser.focus(&end)?;
    let rect = browser.rect(&end)?;
    if !is_inside(&rect, MENU_LOW) {
        return Err(format!(
            "页面可见部分为 {MENU_LOW:?} 时，菜单的最后一个链接应能滚动到其中，实际位于 {rect}"
        ));
    }

    // 转到宽屏之前菜单是打开的，之后不再是弹出层；转回窄屏仍是收起的。窗口大小改变时菜单会收起，因此在
    // 新的大小下重新打开页面。
    browser.show_in(MENU_TALL)?;
    browser.open(&page)?;
    let (list, brand) = (browser.find(MENU_LIST)?, browser.find(BRAND)?);
    browser.click(&browser.find(MENU)?)?;
    let was_open = wait_until(|| browser.is_displayed(&list))?;
    browser.show_in(MENU_WIDE)?;
    let is_beside = wait_until(|| {
        let [brand, list] = [browser.rect(&brand)?, browser.rect(&list)?];
        Ok(side(&brand, "x") + side(&brand, "width") <= side(&list, "x"))
    })?;
    browser.show_in(MENU_TALL)?;
    let is_open = browser.is_displayed(&list)?;
    if !was_open || !is_beside || is_open {
        return Err(format!(
            "菜单应在转到宽屏后收起：之前打开 {was_open}，宽屏上在标志右侧 {is_beside}，转回后打开 {is_open}"
        ));
    }
    logs.push("窄屏的菜单可以到达最后一个链接，转到宽屏后导航回到页首".to_owned());
    Ok(())
}

/// 页首的玻璃由着色器绘制，换主题时有引力波，窄屏的菜单由按钮的玻璃胀开。着色器无法编译时，页面改用样式
/// 绘制的玻璃，仍可使用，因此要单独核对。
fn check_glass(browser: &Browser<'_>, port: u16, logs: &mut Vec<String>) -> Result<(), String> {
    let page = format!("http://127.0.0.1:{port}{}", GUIDES[0]);
    browser.show_in(WINDOW)?;
    browser.open(&page)?;
    let (root, list) = (browser.find("html")?, browser.find(MENU_LIST)?);
    let is_drawn = wait_until(|| browser.has(&list, DRAWN))?;
    let button = browser.find(THEME)?;
    // 引力波的脚本另外下载，下载完之前直接换主题，因此隔一段时间再按一次。
    let mut pressed = None::<Instant>;
    let has_wave = wait_until(|| {
        if pressed.is_none_or(|at| at.elapsed() > RETRY) {
            browser.press(&button)?;
            pressed = Some(Instant::now());
        }
        browser.has(&root, WAVING)
    })?;
    let has_ended = wait_until(|| browser.has(&root, WAVING).map(|is_waving| !is_waving))?;

    browser.show_in(PHONE)?;
    browser.open(&page)?;
    let (menu, list) = (browser.find(MENU)?, browser.find(MENU_LIST)?);
    let is_ready = wait_until(|| browser.has(&list, MENU_GLASS))?;
    browser.click(&menu)?;
    let is_open =
        wait_until(|| Ok(browser.attribute(&list, MENU_GLASS)?.as_deref() == Some("open")))?;
    let errors = browser.errors()?;
    let steps = [is_drawn, has_wave, has_ended, is_ready, is_open];
    if steps.contains(&false) || !errors.is_empty() {
        return Err(format!(
            "玻璃与引力波没有全部绘制：页首、引力波出现、引力波离开、菜单准备好、菜单胀开依次为 {steps:?}\n{errors}"
        ));
    }
    logs.push("页首的玻璃、换主题的引力波与窄屏的菜单都由着色器绘制".to_owned());
    Ok(())
}

/// 菜单打开期间系统换了明暗，或开启了高对比度，画好的背景不再有效：菜单保持打开，改由样式绘制，收起后按钮
/// 复原。关闭高对比度后，玻璃重新由着色器绘制。
fn check_menu_glass(
    browser: &Browser<'_>,
    port: u16,
    logs: &mut Vec<String>,
) -> Result<(), String> {
    browser.show_in(PHONE)?;
    browser.open(&format!("http://127.0.0.1:{port}{}", GUIDES[0]))?;
    let (menu, list) = (browser.find(MENU)?, browser.find(MENU_LIST)?);
    let mut steps = vec![wait_until(|| browser.has(&list, MENU_GLASS))?];
    for setting in [
        ("prefers-color-scheme", "dark"),
        ("forced-colors", "active"),
    ] {
        browser.emulate(None)?;
        browser.click(&menu)?;
        steps.push(wait_until(|| {
            Ok(browser.attribute(&list, MENU_GLASS)?.as_deref() == Some("open"))
        })?);
        browser.emulate(Some(setting))?;
        let is_plain =
            wait_until(|| Ok(!browser.has(&list, MENU_GLASS)? && !browser.has(&menu, THROWN)?))?;
        steps.push(is_plain && browser.is_displayed(&list)?);
        browser.key(ESCAPE)?;
        steps.push(
            wait_until(|| Ok(!browser.is_displayed(&list)?))? && !browser.has(&menu, THROWN)?,
        );
    }
    steps.push(wait_until(|| Ok(!browser.has(&menu, DRAWN)?))?);
    browser.emulate(None)?;
    steps.push(wait_until(|| browser.has(&menu, DRAWN))?);
    let errors = browser.errors()?;
    if steps.contains(&false) || !errors.is_empty() {
        return Err(format!(
            "系统换明暗与开启高对比度时，打开的菜单应交还给样式绘制，按钮随后复原：菜单准备好，\
             两次各为胀开、交还、收起，最后是撤去玻璃与恢复，依次为 {steps:?}\n{errors}"
        ));
    }
    logs.push("菜单打开期间系统换明暗或开启高对比度，菜单仍可使用，收起后按钮复原".to_owned());
    Ok(())
}

/// 悬停着的按钮随窗口缩窄而隐去后，静止的页面不再重画玻璃。
fn check_idle_glass(
    browser: &Browser<'_>,
    port: u16,
    logs: &mut Vec<String>,
) -> Result<(), String> {
    browser.show_in(WIDE_ONLY_WINDOW)?;
    browser.open(&format!("http://127.0.0.1:{port}{}", GUIDES[0]))?;
    let button = browser.find(WIDE_ONLY)?;
    let is_drawn = wait_until(|| browser.has(&button, DRAWN))?;
    // 只移动鼠标，不按下。
    browser.tap(&button, 0.0, 0)?;
    thread::sleep(GLASS_RESTS);
    browser.show_in(NARROW_WINDOW)?;
    browser.tap(&browser.find("h1")?, 0.0, 0)?;
    if !is_drawn || browser.is_displayed(&button)? {
        return Err("窗口缩窄后，悬停着的按钮没有隐去".to_owned());
    }
    confirm_idle_glass(browser, "悬停着的按钮隐去后")?;
    logs.push("悬停着的按钮随窗口缩窄而隐去后，页首的玻璃不再重画".to_owned());
    Ok(())
}

/// 首屏暂停时，导航上的透镜还在移动，窗口就缩窄、导航隐去：静止的首屏不再重画玻璃。
fn check_idle_street(
    browser: &Browser<'_>,
    port: u16,
    logs: &mut Vec<String>,
) -> Result<(), String> {
    browser.show_in(WIDE_ONLY_WINDOW)?;
    browser.open(&format!("http://127.0.0.1:{port}{}", PAGES[0]))?;
    let hero = browser.find(HERO)?;
    let is_live = wait_until(|| Ok(browser.state(&hero)? == "live"))?;
    browser.press(&browser.find(PLAY)?)?;
    // 按下之前浏览器会把按钮滚动到窗口中，首屏因此离开，要再回到顶部。
    browser.scroll(-WHOLE_PAGE)?;
    let links = [browser.find(MENU_START)?, browser.find(MENU_MIDDLE)?];
    let mut pointed = links.iter().cycle();
    let mut point = || {
        pointed
            .next()
            .map_or(Ok(()), |link| browser.tap(link, 0.0, 0))
    };
    // 车流完全停下之前，每一帧都连同街景一起画。
    let is_moving = wait_until(|| Ok(browser.calls(STREET_SCRIPT, STREET_GLASS, &mut point)? > 0))?;
    point()?;
    browser.show_in(NARROW_WINDOW)?;
    let is_hidden = !browser.is_displayed(&links[0])?;
    let is_idle = wait_until(|| {
        let calls = |function| browser.calls(STREET_SCRIPT, function, || Ok(()));
        Ok(calls(STREET_FRAME)? > 0 && calls(STREET_GLASS)? == 0)
    })?;
    if !(is_live && is_moving && is_hidden && is_idle) {
        return Err(format!(
            "首屏暂停时，透镜移动期间应重画玻璃，导航隐去后应停下：车流出现为 {is_live}，移动时重画为 {is_moving}，\
             导航隐去为 {is_hidden}，此后停下为 {is_idle}"
        ));
    }
    logs.push("导航随窗口缩窄而隐去后，暂停的首屏不再重画玻璃".to_owned());
    Ok(())
}

/// 录屏滚到页首后面仍在播放时，导航的玻璃里也是此刻的画面；播放之前和暂停之后不再重画。
fn check_live_glass(
    browser: &Browser<'_>,
    port: u16,
    logs: &mut Vec<String>,
) -> Result<(), String> {
    browser.show_in(WINDOW)?;
    browser.open(&format!("http://127.0.0.1:{port}{}", GALLERY[0].0))?;
    let list = browser.find(MENU_LIST)?;
    let is_drawn = wait_until(|| browser.has(&list, DRAWN))?;
    let [player, stage] = [browser.find(PLAYER)?, browser.find(STAGE)?];
    let link = browser.find(MENU_MIDDLE)?;
    let put_behind = || {
        browser.scroll(-WHOLE_PAGE)?;
        browser.scroll(side(&browser.rect(&stage)?, "y") as i32 + NUDGE)
    };
    put_behind()?;
    // 画面上的按键提示此时没有显示，它的玻璃也不应空转。
    confirm_idle_glass(browser, "录屏还没有播放时")?;
    browser.press(&browser.find(&format!("{PLAYER} li button"))?)?;
    let is_playing = wait_until(|| Ok(browser.state(&player)? == "playing"))?;
    put_behind()?;
    thread::sleep(GLASS_RESTS);
    let before = browser.image(&link)?;
    let is_followed = wait_until(|| Ok(browser.image(&link)? != before))?;
    if browser.state(&player)? == "playing" {
        browser.press(&browser.find(TOGGLE)?)?;
    }
    let has_stopped = wait_until(|| Ok(browser.state(&player)? != "playing"))?;
    if !(is_drawn && is_playing && is_followed && has_stopped) {
        return Err(format!(
            "录屏在页首后面播放时，玻璃里的画面应跟着更新：由着色器绘制为 {is_drawn}，录屏播放为 {is_playing}，\
             画面更新为 {is_followed}，录屏停下为 {has_stopped}"
        ));
    }
    confirm_idle_glass(browser, "页首后面的录屏停下后")?;
    logs.push("录屏在页首后面播放时，玻璃里的画面跟着更新，停下后不再重画".to_owned());
    Ok(())
}

/// 按住导航中的链接再拖走，浏览器改为拖动链接；透镜仍须收回，否则这一排的文字一直由它绘制。
fn check_lens(browser: &Browser<'_>, port: u16, logs: &mut Vec<String>) -> Result<(), String> {
    browser.show_in(WINDOW)?;
    browser.open(&format!("http://127.0.0.1:{port}{}", GUIDES[0]))?;
    let (list, text) = (browser.find(MENU_LIST)?, browser.find("h1")?);
    let is_drawn = wait_until(|| browser.has(&list, DRAWN))?;
    let link = browser.find(MENU_MIDDLE)?;
    browser.tap(&link, 0.0, 0)?;
    browser.drag("mousePressed", &link)?;
    let is_lifted = wait_until(|| browser.has(&list, LIFTED))?;
    browser.drag("mouseMoved", &text)?;
    browser.drag("mouseReleased", &text)?;
    let is_returned = wait_until(|| Ok(!browser.has(&list, LIFTED)?))?;
    if !(is_drawn && is_lifted && is_returned) {
        return Err(format!(
            "按住导航中的链接时透镜应浮起，拖走之后应收回，实际浮起为 {is_lifted}，收回为 {is_returned}"
        ));
    }
    logs.push("按住导航中的链接再拖走，透镜随之收回".to_owned());
    Ok(())
}

/// 首屏的街景没有加载到，改为静态画面之后：加载期间浮起的导航文字交还给浏览器显示；画面滚到页首后面时，
/// 玻璃透出它。引力波与玻璃用同一份代码重画页面，不再另外核对。
fn check_fallback(
    browser: &Browser<'_>,
    shared: &Shared,
    port: u16,
    logs: &mut Vec<String>,
) -> Result<(), String> {
    let set = |place: &Mutex<Option<&'static str>>, file| -> Result<(), String> {
        *place.lock().map_err(|error| error.to_string())? = file;
        Ok(())
    };
    set(&shared.late, Some(VEHICLES))?;
    browser.show_in(WINDOW)?;
    // 高对比度时页首的玻璃由样式绘制，只有街景能收回自己浮起的透镜。
    browser.emulate(Some(("forced-colors", "active")))?;
    browser.open(&format!("http://127.0.0.1:{port}/"))?;
    let (root, list) = (browser.find("html")?, browser.find(MENU_LIST)?);
    let reaches =
        |step: &str| wait_until(|| Ok(browser.attribute(&root, STREET)?.as_deref() == Some(step)));
    let is_open = reaches("open")?;
    let link = browser.find(MENU_MIDDLE)?;
    browser.tap(&link, 0.0, 0)?;
    browser.drag("mousePressed", &link)?;
    let is_lifted = wait_until(|| browser.has(&list, LIFTED))?;
    // 扣住的文件改为不存在，送到一半就断开。
    set(&shared.missing, Some(VEHICLES))?;
    set(&shared.late, None)?;
    let has_failed = reaches("failed")?;
    let text = browser.find("h1")?;
    browser.drag("mouseMoved", &text)?;
    browser.drag("mouseReleased", &text)?;
    let is_returned = wait_until(|| Ok(!browser.has(&list, LIFTED)?))?;
    browser.emulate(None)?;
    set(&shared.missing, None)?;
    if !(is_open && is_lifted && has_failed && is_returned) {
        return Err(format!(
            "首屏的街景加载到一半失败时：街景出现为 {is_open}，导航的透镜浮起为 {is_lifted}，改为静态画面为 \
             {has_failed}，导航的文字恢复显示为 {is_returned}"
        ));
    }

    // 样式绘制的磨砂玻璃也透出画面，截图之后都要确认玻璃仍由着色器绘制。
    let is_drawn = wait_until(|| browser.has(&list, DRAWN))?;
    thread::sleep(GLASS_RESTS);
    let plain = browser.detail(&list)?;
    browser.scroll(PICTURE_BEHIND)?;
    thread::sleep(GLASS_RESTS);
    let filled = browser.detail(&list)?;
    if !is_drawn || !browser.has(&list, DRAWN)? || filled * 4 < plain * 5 {
        return Err(format!(
            "首屏停在静态画面上，画面滚到页首后面时应透过着色器绘制的玻璃看到：滚动前由它绘制为 {is_drawn}，\
             导航的截图由 {plain} 字节变为 {filled} 字节"
        ));
    }
    check_late_picture(browser, shared, &list, logs)?;
    // 没有加载到的报错在意料之中，不留给后面的核对。
    browser.errors()?;
    logs.push("首屏的街景没有加载到时，导航的文字恢复显示，静态画面透过页首的玻璃".to_owned());
    Ok(())
}

/// 换主题后，新的静态画面在引力波离开之后才到：不必等访客滚动，页首的玻璃就透出它，随后不再重画。
fn check_late_picture(
    browser: &Browser<'_>,
    shared: &Shared,
    list: &str,
    logs: &mut Vec<String>,
) -> Result<(), String> {
    let hold = |file| -> Result<(), String> {
        *shared.late.lock().map_err(|error| error.to_string())? = file;
        Ok(())
    };
    let root = browser.find("html")?;
    hold(Some(STILL))?;
    browser.tap(&browser.find(THEME)?, 0.0, 1)?;
    let has_wave = wait_until(|| browser.has(&root, WAVING))?;
    let has_ended = wait_until(|| Ok(!browser.has(&root, WAVING)?))?;
    thread::sleep(GLASS_RESTS);
    let empty = browser.detail(list)?;
    hold(None)?;
    let is_filled = wait_until(|| Ok(browser.detail(list)? * 10 >= empty * 11))?;
    if !(has_wave && has_ended && is_filled && browser.has(list, DRAWN)?) {
        return Err(format!(
            "换主题后，晚到的静态画面应透过着色器绘制的玻璃看到：引力波出现为 {has_wave}，离开为 {has_ended}，\
             导航的截图由 {empty} 字节变为 {} 字节",
            browser.detail(list)?
        ));
    }
    confirm_idle_glass(browser, "晚到的静态画面画进玻璃后")?;
    logs.push("换主题后，晚到的静态画面不必滚动就透过页首的玻璃".to_owned());
    Ok(())
}

/// 等玻璃停下，再确认它不会重画。
fn confirm_idle_glass(browser: &Browser<'_>, moment: &str) -> Result<(), String> {
    thread::sleep(GLASS_RESTS);
    let calls = browser.glass_calls()?;
    if calls == 0 {
        return Ok(());
    }
    Err(format!(
        "{moment}，静止的页面不应再重画玻璃，一秒里却调用了 {calls} 次它的函数"
    ))
}

/// 网站的脚本中有没有名称以 `name` 开头的。
fn has_script(dist: &Path, name: &str) -> Result<bool, String> {
    let scripts = fs::read_dir(dist.join("_astro")).map_err(|error| error.to_string())?;
    Ok(scripts
        .flatten()
        .any(|script| script.file_name().to_string_lossy().starts_with(name)))
}

/// 元素的位置或大小，以页面左上角为起点。读不到数值时，任何比较的结果都为假。
fn side(rect: &Value, name: &str) -> f64 {
    rect[name].as_f64().unwrap_or(f64::NAN)
}

/// 元素是否完整位于没有滚动的页面的可见部分中。
fn is_inside(rect: &Value, (width, height): (u32, u32)) -> bool {
    let [x, y, w, h] = ["x", "y", "width", "height"].map(|name| side(rect, name));
    w > 0.0
        && h > 0.0
        && x >= 0.0
        && y >= 0.0
        && x + w <= f64::from(width)
        && y + h <= f64::from(height)
}

/// 选过的主题在重新打开页面后仍然有效。
fn check_theme(browser: &Browser<'_>, port: u16, logs: &mut Vec<String>) -> Result<(), String> {
    let page = format!("http://127.0.0.1:{port}{}", GUIDES[0]);
    browser.open(&page)?;
    let button = browser.find(THEME)?;
    let chosen = |browser: &Browser<'_>| browser.attribute(&browser.find("html")?, CHOSEN_THEME);
    let before = chosen(browser)?;
    browser.press(&button)?;
    let after = chosen(browser)?;
    browser.open(&page)?;
    let reopened = chosen(browser)?;
    if before.is_some() || after.is_none() || after != reopened {
        return Err(format!(
            "换主题后应保持选择：之前为 {before:?}，按下按钮后为 {after:?}，重新打开后为 {reopened:?}"
        ));
    }
    logs.push("换主题后重新打开页面，仍是选过的主题".to_owned());
    Ok(())
}

/// 每页都可以打开另一种语言的页面；不存在的地址显示 404 页面。首页的演示还没有取到，不占用处理器。
fn check_navigation(
    browser: &Browser<'_>,
    gate: &Mutex<()>,
    port: u16,
    pages: &[(&str, &str)],
    logs: &mut Vec<String>,
) -> Result<(), String> {
    let origin = format!("http://127.0.0.1:{port}");
    let held = gate.lock().map_err(|error| error.to_string())?;
    for (page, translated) in pages {
        browser.open(&format!("{origin}{page}"))?;
        browser.click(&browser.find(LANGUAGE)?)?;
        let expected = format!("{origin}{translated}");
        if !wait_until(|| Ok(browser.address()? == expected))? {
            return Err(format!(
                "从 `{page}` 切换语言应到达 `{translated}`，实际为 {}",
                browser.address()?
            ));
        }
    }
    drop(held);
    let errors = browser.errors()?;
    browser.open(&format!("{origin}{MISSING}"))?;
    browser.find(NOT_FOUND)?;
    // 浏览器把 404 应答本身也记为一条错误。
    let refused = browser.errors()?;
    if !errors.is_empty() || refused.lines().count() != 1 || !refused.contains("404") {
        return Err(format!(
            "语言切换或 404 页面有错误，或应答不是 404:\n{errors}\n{refused}"
        ));
    }
    logs.push("每页都可以切换语言，不存在的地址显示 404 页面".to_owned());
    Ok(())
}

/// 首页的演示正在播放时，就地换成另一种语言（docs/design/website.md §5.3）：不重新载入，模拟接着运行，
/// 文字与地址和直接打开译文相同。
fn check_live_language(
    browser: &Browser<'_>,
    gate: &Mutex<()>,
    port: u16,
    logs: &mut Vec<String>,
) -> Result<(), String> {
    let origin = format!("http://127.0.0.1:{port}");
    let (page, translated) = TRANSLATIONS[0];
    let address = format!("{origin}{translated}");
    // 500 像素宽下语言切换链接仍在页首直接可见，同时能显著降低软件渲染引力波过渡的开销。
    browser.show_in(CLOCK_WINDOW)?;
    // 画面播放时，每个命令都要等一帧，因此在取到演示之前找出各元素。
    let held = gate.lock().map_err(|error| error.to_string())?;
    browser.open(&address)?;
    let expected = browser.texts(&browser.find_translated()?)?;
    browser.open(&format!("{origin}{page}"))?;
    let (hero, link) = (browser.find(HERO)?, browser.find(LANGUAGE)?);
    let elements = browser.find_translated()?;
    drop(held);

    if !wait_until(|| Ok(browser.state(&hero)? == "live"))? {
        return Err(format!("`{page}` 的演示没有开始播放"));
    }
    let before = browser.step_of(&hero)?;
    browser.click(&link)?;
    // 重新载入的页面中，原来的元素不再有效。
    let shown = || {
        browser
            .texts(&elements)
            .map_err(|error| format!("演示播放时换语言重新载入了页面: {error}"))
    };
    if !wait_until(|| Ok(shown()? == expected))? {
        return Err(format!(
            "就地换语言后，文字应为 {expected:?}，实际为 {:?}",
            shown()?
        ));
    }
    let (reached, state, after) = (
        browser.address()?,
        browser.state(&hero)?,
        browser.step_of(&hero)?,
    );
    let errors = browser.errors()?;
    if reached != address || state != "live" || after < before || !errors.is_empty() {
        return Err(format!(
            "就地换语言后，地址应为 {address}，实际为 {reached}；演示状态为 {state}，第 {before} 步变为第 {after} 步\n{errors}"
        ));
    }
    logs.push(format!(
        "演示播放时就地换语言，模拟接着运行，由第 {before} 步到第 {after} 步"
    ));
    Ok(())
}

/// 反复判断，直到成立或超过 `DEADLINE`。
fn wait_until(mut is_met: impl FnMut() -> Result<bool, String>) -> Result<bool, String> {
    let start = Instant::now();
    while !is_met()? {
        if start.elapsed() > DEADLINE {
            return Ok(false);
        }
        thread::sleep(POLL);
    }
    Ok(true)
}

/// 演示只按访客看得见的时间推进（docs/design/website.md §5.3），停下期间的时间不补算。
fn check_clock(browser: &Browser<'_>, logs: &mut Vec<String>) -> Result<(), String> {
    // 旧首页的画面在文字下方，较小的窗口回到顶部时看不到它；它绘制得快，不需要缩小窗口。
    let window = if browser.is_old { WINDOW } else { CLOCK_WINDOW };
    browser.resize(window)?;
    browser.scroll(-WHOLE_PAGE)?;
    let step_target = browser.find(if browser.is_old { PROGRESS } else { HERO })?;
    let play = browser.find(PLAY)?;
    // 第一次按下使按钮获得焦点，之后只需发送按键。
    browser.press(&play)?;
    let paused = browser.step_of(&step_target)?;
    browser.minimise()?;
    thread::sleep(HIDDEN);
    browser.resize(window)?;
    thread::sleep(RESUMED);
    let step = browser.step_of(&step_target)?;
    if step != paused {
        return Err(format!(
            "手工暂停后演示仍在推进：第 {paused} 步变为第 {step} 步"
        ));
    }
    check_break(
        browser,
        &step_target,
        "隐藏标签页后恢复",
        || browser.minimise(),
        || browser.resize(window),
        logs,
    )?;
    check_break(
        browser,
        &step_target,
        "移出屏幕后移回",
        || browser.scroll(WHOLE_PAGE),
        || browser.scroll(-WHOLE_PAGE),
        logs,
    )
}

/// 从暂停开始：播放、停下、恢复、再暂停。恢复后推进的步数与从外部量得的可见时间比较；外部时间包含命令的
/// 往返，因此是推进量的上限。只有停下的时间比这个上限长，补算才一定会超出它；机器较慢时加长后重做。
///
/// 页面每帧最多推进 12 拍，恢复后第一帧以内的偏差小于往返时间，在这里看不出来。
fn check_break(
    browser: &Browser<'_>,
    step_target: &str,
    action: &str,
    stop: impl Fn() -> Result<(), String>,
    resume: impl Fn() -> Result<(), String>,
    logs: &mut Vec<String>,
) -> Result<(), String> {
    let mut length = HIDDEN;
    for _ in 0..HIDDEN_ATTEMPTS {
        browser.strike()?;
        stop()?;
        let (stopped, since) = wait_still(browser, step_target, length)
            .map_err(|error| format!("{action}：演示没有停下，{error}"))?;
        let hidden = since.elapsed();
        let start = Instant::now();
        resume()?;
        if !wait_until(|| Ok(browser.step_of(step_target)? != stopped))? {
            return Err(format!("{action}：演示停在第 {stopped} 步，没有继续"));
        }
        browser.strike()?;
        let limit = most_ticks(start.elapsed());
        let ticks = browser.step_of(step_target)?.saturating_sub(stopped);
        if !can_show_catching_up(hidden, limit) {
            length = hidden.max(start.elapsed()) * 2;
            continue;
        }
        if ticks > limit {
            return Err(format!(
                "{action}：停下 {hidden:.1?} 后，演示推进了 {ticks} 步，超过可见时间对应的 {limit} 步"
            ));
        }
        logs.push(format!(
            "{action}：停下 {hidden:.1?} 后，演示推进了 {ticks} 步，没有超过可见时间对应的 {limit} 步"
        ));
        return Ok(());
    }
    Err(format!(
        "{action}：恢复用去的时间始终比停下的时间长，核对不出演示是否补算"
    ))
}

/// 等到步数有 `length` 这么久没有变化，返回这个步数与它开始不变的时刻。
fn wait_still(
    browser: &Browser<'_>,
    step_target: &str,
    length: Duration,
) -> Result<(u64, Instant), String> {
    let start = Instant::now();
    let mut still = (browser.step_of(step_target)?, Instant::now());
    while still.1.elapsed() < length {
        if start.elapsed() > DEADLINE + length {
            return Err(format!("第 {} 步仍在变化", still.0));
        }
        thread::sleep(POLL);
        let step = browser.step_of(step_target)?;
        if step != still.0 {
            still = (step, Instant::now());
        }
    }
    Ok(still)
}

/// 可见 `visible` 这么久，页面写出的步数最多增加多少。停下时写出的步数可能还差不到 `MARK_TICKS` 步。
fn most_ticks(visible: Duration) -> u64 {
    ticks_in(visible) + MARK_TICKS
}

/// 停下期间对应的步数超过上限时，补算一定会被发现。
fn can_show_catching_up(hidden: Duration, limit: u64) -> bool {
    ticks_in(hidden) > limit
}

fn ticks_in(time: Duration) -> u64 {
    u64::try_from(time.as_millis() / TICK_MS).unwrap_or(u64::MAX)
}

/// 文字中的第一个数，例如 `1625` 或 `Step 1,625, 100 cars on the road`。
fn first_number(text: &str) -> Option<u64> {
    let start = text.find(|character: char| character.is_ascii_digit())?;
    text[start..]
        .chars()
        .take_while(|character| character.is_ascii_digit() || *character == ',')
        .filter(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .ok()
}

/// 一个浏览器会话。除指定页面可见部分的大小外，只用选择器与标准的 WebDriver 命令；不向页面注入脚本。
struct Browser<'a> {
    driver: &'a Driver,
    session: String,
    /// 正在核对 `OLD_HOMES` 中的旧首页。
    is_old: bool,
}

impl Browser<'_> {
    fn command(&self, method: &str, path: &str, body: &Value) -> Result<Value, String> {
        self.driver
            .request(method, &format!("{}{path}", self.session), body)
    }

    /// 返回元素在本会话中的路径。
    fn find(&self, selector: &str) -> Result<String, String> {
        let query = json!({ "using": "css selector", "value": selector });
        let element = self.command("POST", "/element", &query)?;
        element
            .as_object()
            .and_then(|reference| reference.values().next()?.as_str())
            .map(|id| format!("/element/{id}"))
            .ok_or_else(|| format!("ChromeDriver 没有返回 `{selector}`: {element}"))
    }

    /// 放进页面的各段录屏：文件地址与放到的位置，单位为秒。
    fn clips(&self) -> Result<Vec<(String, f64)>, String> {
        let start = Instant::now();
        loop {
            // 换外观时，读到一半的一段可能刚被接替并移除，此时重新读一遍。
            match self.read_clips() {
                Err(error)
                    if error.contains("stale element reference") && start.elapsed() < DEADLINE => {}
                clips => return clips,
            }
        }
    }

    fn read_clips(&self) -> Result<Vec<(String, f64)>, String> {
        let query = json!({ "using": "css selector", "value": VIDEOS });
        let found = self.command("POST", "/elements", &query)?;
        let ids = found.as_array().into_iter().flatten();
        ids.filter_map(|clip| clip.as_object()?.values().next()?.as_str())
            .map(|id| {
                let of = |name| {
                    self.command("GET", &format!("/element/{id}/property/{name}"), &json!({}))
                };
                let source = of("src")?.as_str().unwrap_or_default().to_owned();
                Ok((source, of("currentTime")?.as_f64().unwrap_or(f64::NAN)))
            })
            .collect()
    }

    /// 打开示例页，从中间一步播放第一段录屏，返回它的播放器。
    fn play_first_clip(&self, port: u16) -> Result<String, String> {
        self.open(&format!("http://127.0.0.1:{port}{}", GALLERY[0].0))?;
        let player = self.find(PLAYER)?;
        self.press(&self.find(&format!("{PLAYER} li:nth-child(2) button"))?)?;
        if wait_until(|| Ok(self.state(&player)? == "playing"))? {
            return Ok(player);
        }
        Err("录屏没有从选中的步骤播放".to_owned())
    }

    /// 逐次向下滚动，直到录屏暂停。总距离足以让画面离开屏幕，用时远短于录屏。
    fn scroll_until_paused(&self, player: &str) -> Result<bool, String> {
        for _ in 0..NUDGES {
            self.scroll(NUDGE)?;
            if self.state(player)? == "paused" {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// 页面脚本写在演示区域上的状态。
    fn state(&self, element: &str) -> Result<String, String> {
        let state = self.attribute(element, "data-state")?;
        Ok(state.unwrap_or_default())
    }

    fn attribute(&self, element: &str, name: &str) -> Result<Option<String>, String> {
        let value = self.command("GET", &format!("{element}/attribute/{name}"), &json!({}))?;
        Ok(value.as_str().map(str::to_owned))
    }

    fn has(&self, element: &str, name: &str) -> Result<bool, String> {
        Ok(self.attribute(element, name)?.is_some())
    }

    /// 元素显示出来的文字。
    fn text(&self, element: &str) -> Result<String, String> {
        let text = self.command("GET", &format!("{element}/text"), &json!({}))?;
        Ok(text.as_str().unwrap_or_default().to_owned())
    }

    /// 滑块的数值，没有四舍五入。读不到时，任何比较的结果都为假。
    fn value(&self, slider: &str) -> Result<f64, String> {
        let property = format!("{slider}/property/valueAsNumber");
        let value = self.command("GET", &property, &json!({}))?;
        Ok(value.as_f64().unwrap_or(f64::NAN))
    }

    fn is_enabled(&self, element: &str) -> Result<bool, String> {
        let is_enabled = self.command("GET", &format!("{element}/enabled"), &json!({}))?;
        Ok(is_enabled == true)
    }

    fn is_displayed(&self, element: &str) -> Result<bool, String> {
        let shown = self.command("GET", &format!("{element}/displayed"), &json!({}))?;
        Ok(shown == true)
    }

    fn open(&self, url: &str) -> Result<(), String> {
        self.command("POST", "/url", &json!({ "url": url }))
            .map(|_| ())
    }

    fn address(&self) -> Result<String, String> {
        let url = self.command("GET", "/url", &json!({}))?;
        Ok(url.as_str().unwrap_or_default().to_owned())
    }

    fn find_translated(&self) -> Result<Vec<String>, String> {
        TRANSLATED_TEXT.iter().map(|part| self.find(part)).collect()
    }

    /// 元素中的全部文字，不论是否显示。
    fn texts(&self, elements: &[String]) -> Result<Vec<Value>, String> {
        elements
            .iter()
            .map(|element| {
                self.command(
                    "GET",
                    &format!("{element}/property/textContent"),
                    &json!({}),
                )
            })
            .collect()
    }

    /// 元素上边缘在整个页面中的位置，与滚动无关。
    fn top(&self, element: &str) -> Result<Value, String> {
        Ok(self.rect(element)?["y"].take())
    }

    /// 元素在整个页面中的位置与大小。
    fn rect(&self, element: &str) -> Result<Value, String> {
        self.command("GET", &format!("{element}/rect"), &json!({}))
    }

    /// 焦点移到链接上，浏览器随之把它滚动到可见的位置。
    fn focus(&self, link: &str) -> Result<(), String> {
        self.command("POST", &format!("{link}/value"), &json!({ "text": SHIFT }))
            .map(|_| ())
    }

    /// 控制台里的错误。被安全策略拦下的内容与脚本错误都在其中。
    fn errors(&self) -> Result<String, String> {
        let log = self.command("POST", "/se/log", &json!({ "type": "browser" }))?;
        let errors: Vec<_> = log
            .as_array()
            .into_iter()
            .flatten()
            .filter(|entry| entry["level"] == "SEVERE")
            .filter_map(|entry| entry["message"].as_str())
            .collect();
        Ok(errors.join("\n"))
    }

    fn click(&self, element: &str) -> Result<(), String> {
        self.command("POST", &format!("{element}/click"), &json!({}))
            .map(|_| ())
    }

    /// 用键盘按下按钮。滚动命令返回时页面可能还没有移动，而鼠标点击先算出位置再按下，会按到移过来的
    /// 其他元素，例如页眉的链接。
    fn press(&self, button: &str) -> Result<(), String> {
        self.command(
            "POST",
            &format!("{button}/value"),
            &json!({ "text": ENTER }),
        )
        .map(|_| ())
    }

    /// 一秒里调用绘制玻璃的函数多少次。
    fn glass_calls(&self) -> Result<u64, String> {
        self.calls(GLASS_SCRIPT, "", || Ok(()))
    }

    /// 从 `act` 开始的一秒里调用脚本中的函数多少次。`script` 是脚本名称的开头；`function` 为空时计入其中全部
    /// 函数。
    fn calls(
        &self,
        script: &str,
        function: &str,
        act: impl FnOnce() -> Result<(), String>,
    ) -> Result<u64, String> {
        self.profile("enable", &json!({}))?;
        self.profile("startPreciseCoverage", &json!({ "callCount": true }))?;
        act()?;
        thread::sleep(Duration::from_secs(1));
        let coverage = self.profile("takePreciseCoverage", &json!({}))?;
        self.profile("stopPreciseCoverage", &json!({}))?;
        self.profile("disable", &json!({}))?;
        let scripts = coverage["result"].as_array().ok_or("没有读到调用次数")?;
        let wanted = scripts.iter().filter(|found| {
            let url = found["url"].as_str().unwrap_or_default();
            url.rsplit('/')
                .next()
                .is_some_and(|name| name.starts_with(script))
        });
        Ok(wanted
            .filter_map(|found| found["functions"].as_array())
            .flatten()
            .filter(|found| function.is_empty() || found["functionName"] == function)
            .filter_map(|found| found["ranges"][0]["count"].as_u64())
            .sum())
    }

    fn profile(&self, name: &str, params: &Value) -> Result<Value, String> {
        let call = json!({ "cmd": format!("Profiler.{name}"), "params": params });
        self.command("POST", "/goog/cdp/execute", &call)
    }

    /// 用鼠标在元素中心右侧 `right` 处接连点按 `times` 次。元素须已经在窗口中。
    fn tap(&self, element: &str, right: f64, times: usize) -> Result<(), String> {
        let id = element.rsplit('/').next().unwrap_or_default();
        let mut actions = vec![json!(
            { "type": "pointerMove", "origin": { ELEMENT: id }, "x": right.round(), "y": 0 }
        )];
        for _ in 0..times {
            actions.extend(
                ["pointerDown", "pointerUp"].map(|kind| json!({ "type": kind, "button": 0 })),
            );
        }
        let mouse = json!({ "type": "pointer", "id": "mouse", "actions": actions });
        self.command("POST", "/actions", &json!({ "actions": [mouse] }))
            .map(|_| ())
    }

    /// 在元素中心按下、按着移来或松开鼠标。页面须停在顶部。WebDriver 移动鼠标时不说明按着哪个键，浏览器不会
    /// 开始拖动链接。
    fn drag(&self, kind: &str, element: &str) -> Result<(), String> {
        let rect = self.rect(element)?;
        let params = json!({
            "type": kind,
            "x": side(&rect, "x") + side(&rect, "width") / 2.0,
            "y": side(&rect, "y") + side(&rect, "height") / 2.0,
            "button": "left",
            "buttons": i32::from(kind != "mouseReleased"),
            "clickCount": 1,
        });
        let call = json!({ "cmd": "Input.dispatchMouseEvent", "params": params });
        self.command("POST", "/goog/cdp/execute", &call).map(|_| ())
    }

    /// 元素截图的大小。画面越空白，截图越小。
    fn detail(&self, element: &str) -> Result<usize, String> {
        Ok(self.image(element)?.as_str().map_or(0, str::len))
    }

    fn image(&self, element: &str) -> Result<Value, String> {
        self.command("GET", &format!("{element}/screenshot"), &json!({}))
    }

    /// 向已有焦点的元素发送回车键。`press` 要先确认按钮可以按下，与页面往返几十次，画面播放时每次都要
    /// 等一帧。
    fn strike(&self) -> Result<(), String> {
        self.key(ENTER)
    }

    fn key(&self, key: &str) -> Result<(), String> {
        let keys = ["keyDown", "keyUp"].map(|kind| json!({ "type": kind, "value": key }));
        let keyboard = json!({ "type": "key", "id": "keyboard", "actions": keys });
        self.command("POST", "/actions", &json!({ "actions": [keyboard] }))
            .map(|_| ())
    }

    fn scroll(&self, distance: i32) -> Result<(), String> {
        let scroll = json!({
            "type": "scroll", "origin": "viewport", "x": 1, "y": 1,
            "deltaX": 0, "deltaY": distance, "duration": 0,
        });
        let wheel = json!({ "type": "wheel", "id": "wheel", "actions": [scroll] });
        self.command("POST", "/actions", &json!({ "actions": [wheel] }))
            .map(|_| ())
    }

    fn step_of(&self, element: &str) -> Result<u64, String> {
        let text = if self.is_old {
            self.text(element)?
        } else {
            self.attribute(element, TICK)?
                .ok_or_else(|| format!("演示没有写出步数 `{TICK}`"))?
        };
        first_number(&text).ok_or_else(|| format!("读不出演示的步数: {text}"))
    }

    /// 最小化的窗口与切到后台的标签页一样，`document.visibilityState` 为 `hidden`。
    fn minimise(&self) -> Result<(), String> {
        self.command("POST", "/window/minimize", &json!({}))
            .map(|_| ())
    }

    /// 指定页面可见部分的大小。窗口有最小宽度，且含浏览器自身的界面，改变窗口做不到。
    fn show_in(&self, (width, height): (u32, u32)) -> Result<(), String> {
        let metrics = json!({
            "width": width, "height": height, "deviceScaleFactor": 0.5, "mobile": false,
        });
        self.command(
            "POST",
            "/goog/cdp/execute",
            &json!({ "cmd": "Emulation.setDeviceMetricsOverride", "params": metrics }),
        )
        .map(|_| ())
    }

    /// 让页面以为系统的一项设置是这个值；`None` 时恢复。
    fn emulate(&self, setting: Option<(&str, &str)>) -> Result<(), String> {
        let features: Vec<_> = setting
            .iter()
            .map(|(name, value)| json!({ "name": name, "value": value }))
            .collect();
        let media = json!({ "features": features });
        self.command(
            "POST",
            "/goog/cdp/execute",
            &json!({ "cmd": "Emulation.setEmulatedMedia", "params": media }),
        )
        .map(|_| ())
    }

    /// 改变窗口大小；最小化的窗口随之恢复。
    fn resize(&self, (width, height): (u32, u32)) -> Result<(), String> {
        self.command(
            "POST",
            "/window/rect",
            &json!({ "width": width, "height": height }),
        )
        .map(|_| ())
    }
}

/// 检查与服务器共用的状态：让服务器表现出的故障，以及它收到的请求。
#[derive(Default)]
struct Shared {
    /// 被占用时，`.wasm` 与录屏的请求一直等待。
    gate: Mutex<()>,
    /// 地址含有这段文字的录屏与车辆模型只送出开头的 [`CLIP_HEAD`]，图片完全不送出，其余一直等待。
    late: Mutex<Option<&'static str>>,
    /// 网页中的前一段文字换成后一段。
    edit: Mutex<Option<[String; 2]>>,
    /// 地址含有这段文字的文件视为不存在；已经送出开头的，不再送出其余部分。
    missing: Mutex<Option<&'static str>>,
    /// 录屏被请求的次数。
    clips: AtomicU32,
}

impl Shared {
    /// 换外观，新的一段只收到开头：已经跳到原来那一段的位置，还没有画面。
    fn change_theme(&self, browser: &Browser<'_>) -> Result<(), String> {
        // 只扣住新的一段，原来的一段也许还没有下载完。
        let is_dark = browser.clips()?.iter().any(|(clip, _)| clip.contains(DARK));
        let late = if is_dark { LIGHT } else { DARK };
        *self.late.lock().map_err(|error| error.to_string())? = Some(late);
        // 录屏正在播放，用一次点按完成；`press` 与页面往返几十次，录屏可能因此放完。
        browser.tap(&browser.find(THEME)?, 0.0, 1)?;
        let is_waiting = || Ok(matches!(browser.clips()?.as_slice(), [_, (_, at)] if *at > 0.0));
        if wait_until(is_waiting)? {
            return Ok(());
        }
        Err(format!(
            "换外观后没有载入另一段录屏: {:?}",
            browser.clips()?
        ))
    }

    /// 放行新的一段，等它接替，返回它的位置。
    fn hand_over(&self, browser: &Browser<'_>) -> Result<f64, String> {
        *self.late.lock().map_err(|error| error.to_string())? = None;
        wait_until(|| Ok(browser.clips()?.len() == 1))?;
        match browser.clips()?.as_slice() {
            [(_, at)] => Ok(*at),
            clips => Err(format!("新的一段收到画面后没有接替原来的一段: {clips:?}")),
        }
    }
}

/// 在本机端口上提供静态目录，直到检查结束。只实现浏览器读取文件所需的部分，不存在的地址与
/// GitHub Pages 一样返回 `404.html`。
fn serve(dist: PathBuf, shared: &Arc<Shared>) -> io::Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    let shared = Arc::clone(shared);
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (dist, shared) = (dist.clone(), Arc::clone(&shared));
            // 浏览器会预先打开暂时不用的连接，每个连接单独处理。
            thread::spawn(move || respond(&stream, &dist, &shared));
        }
    });
    Ok(port)
}

fn respond(mut stream: &TcpStream, dist: &Path, shared: &Shared) -> io::Result<()> {
    let mut lines = BufReader::new(stream).lines();
    let request = lines.next().unwrap_or_else(|| Ok(String::new()))?;
    let mut range = None;
    for line in lines {
        let line = line?;
        if line.is_empty() {
            break;
        }
        range = range.or_else(|| range_start(&line));
    }
    let path = request.split_whitespace().nth(1).unwrap_or_default();
    let mut file = dist.join(path.trim_start_matches('/'));
    if path.ends_with('/') {
        file.push("index.html");
    }
    let missing = shared.missing.lock().map_or(None, |script| *script);
    let is_missing = missing.is_some_and(|script| path.contains(script));
    let (status, mut content) = match fs::read(&file) {
        Ok(content) if !is_missing => ("200 OK", content),
        _ => {
            file = dist.join("404.html");
            ("404 Not Found", fs::read(&file)?)
        }
    };
    // 浏览器只执行类型正确的脚本，流式编译也要求 `.wasm` 的类型正确。
    let kind = match file.extension().and_then(|extension| extension.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("css") => "text/css",
        Some("js") => "text/javascript",
        Some("svg") => "image/svg+xml",
        Some("wasm") => {
            drop(shared.gate.lock());
            "application/wasm"
        }
        Some("mp4") => {
            shared.clips.fetch_add(1, Ordering::Relaxed);
            drop(shared.gate.lock());
            "video/mp4"
        }
        Some("webp") => "image/webp",
        Some("woff2") => "font/woff2",
        _ => BINARY,
    };
    let edit = shared.edit.lock().map_or(None, |edit| edit.clone());
    if let (Some([from, to]), true) = (edit, path.ends_with('/')) {
        content = String::from_utf8_lossy(&content)
            .replace(&from, &to)
            .into_bytes();
    }
    // 录屏须能按范围读取，否则浏览器不能跳到还没有下载的位置。
    let start = range.filter(|start| status == "200 OK" && *start < content.len());
    let (status, range) = match start {
        Some(start) => {
            let total = content.len();
            let range = format!("Content-Range: bytes {start}-{}/{total}\r\n", total - 1);
            ("206 Partial Content", range)
        }
        None => (status, String::new()),
    };
    let start = start.unwrap_or(0);
    let content = &content[start..];
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
         Accept-Ranges: bytes\r\n{range}Connection: close\r\n\r\n",
        content.len()
    )?;
    let head = match kind {
        "video/mp4" | BINARY => CLIP_HEAD.saturating_sub(start).min(content.len()),
        "image/webp" => 0,
        _ => return stream.write_all(content),
    };
    stream.write_all(&content[..head])?;
    while shared
        .late
        .lock()
        .is_ok_and(|late| late.is_some_and(|clip| path.contains(clip)))
    {
        thread::sleep(POLL);
    }
    let missing = shared.missing.lock().map_or(None, |file| *file);
    if missing.is_some_and(|file| path.contains(file)) {
        return Ok(());
    }
    stream.write_all(&content[head..])
}

/// 请求从文件的哪个字节开始。浏览器读取录屏时只用 `bytes=起点-` 这一种写法，其余当作读取整个文件。
fn range_start(header: &str) -> Option<usize> {
    let (name, value) = header.split_once(':')?;
    let start = value.trim().strip_prefix("bytes=")?.strip_suffix('-')?;
    name.eq_ignore_ascii_case("range")
        .then(|| start.parse().ok())?
}

/// 只在检查期间运行的 ChromeDriver，丢弃时结束。
struct Driver {
    process: Child,
    port: u16,
}

impl Driver {
    fn start() -> Result<Self, String> {
        let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .and_then(|listener| listener.local_addr())
            .map_err(|error| format!("没有可用的本机端口: {error}"))?
            .port();
        // 与 wasm-bindgen-test-runner 使用同一个变量。
        let program = std::env::var_os("CHROMEDRIVER").unwrap_or_else(|| "chromedriver".into());
        let process = Command::new(program)
            .arg(format!("--port={port}"))
            .stdout(Stdio::null())
            .spawn()
            .map_err(|error| format!("无法启动 ChromeDriver: {error}"))?;
        let driver = Self { process, port };
        let start = Instant::now();
        while driver.connect().is_err() {
            if start.elapsed() > STARTUP {
                return Err(format!(
                    "ChromeDriver 没有在 {} 秒内启动",
                    STARTUP.as_secs()
                ));
            }
            thread::sleep(POLL);
        }
        Ok(driver)
    }

    fn connect(&self) -> io::Result<TcpStream> {
        TcpStream::connect(SocketAddr::from((Ipv4Addr::LOCALHOST, self.port)))
    }

    /// 发送一条 WebDriver 命令，返回应答中的 `value`。
    fn request(&self, method: &str, path: &str, body: &Value) -> Result<Value, String> {
        let (succeeded, content) = self
            .exchange(method, path, &body.to_string())
            .map_err(|error| format!("ChromeDriver 没有应答: {error}"))?;
        let mut content: Value = serde_json::from_slice(&content)
            .map_err(|error| format!("ChromeDriver 的应答无法解析: {error}"))?;
        if succeeded {
            Ok(content["value"].take())
        } else {
            Err(format!("ChromeDriver 拒绝 {method} {path}: {content}"))
        }
    }

    fn exchange(&self, method: &str, path: &str, body: &str) -> io::Result<(bool, Vec<u8>)> {
        let mut stream = self.connect()?;
        stream.set_read_timeout(Some(DEADLINE))?;
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            self.port,
            body.len()
        )?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let succeeded = line.split_whitespace().nth(1) == Some("200");
        // ChromeDriver 应答后不关闭连接，按长度读取正文。
        let mut length = 0;
        while line.trim_end() != "" {
            line.clear();
            reader.read_line(&mut line)?;
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().map_err(io::Error::other)?;
            }
        }
        let mut content = vec![0; length];
        reader.read_exact(&mut content)?;
        Ok((succeeded, content))
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_is_read_from_the_attribute_or_the_progress_text() {
        let step = Some(1_625);
        assert_eq!(first_number("1625"), step);
        assert_eq!(first_number("Step 1,625, 100 cars on the road"), step);
        assert_eq!(first_number("第 1,625 步，路上 100 辆车"), step);
        assert_eq!(first_number(""), None);
    }

    #[test]
    fn a_control_must_lie_completely_in_the_viewport() {
        let rect = |x, y| json!({ "x": x, "y": y, "width": 100, "height": 48 });
        assert!(is_inside(&rect(0, 352), (375, 400)));
        assert!(!is_inside(&rect(0, 353), (375, 400)));
        assert!(!is_inside(&rect(276, 0), (375, 400)));
        assert!(!is_inside(&rect(-1, 0), (375, 400)));
        // 没有显示的元素大小为零。
        let hidden = json!({ "x": 0, "y": 0, "width": 0, "height": 0 });
        assert!(!is_inside(&hidden, (375, 400)));
        assert!(!is_inside(&Value::Null, (375, 400)));
    }

    #[test]
    fn a_clip_is_served_from_the_requested_byte() {
        assert_eq!(range_start("Range: bytes=1024-"), Some(1_024));
        assert_eq!(range_start("range:bytes=0-\r\n"), Some(0));
        assert_eq!(range_start("Range: bytes=0-99"), None);
        assert_eq!(range_start("Content-Range: bytes=5-"), None);
    }

    #[test]
    fn a_break_must_be_longer_than_the_recovery_to_show_catching_up() {
        let seconds = Duration::from_secs;
        assert_eq!(most_ticks(seconds(1)), 62 + MARK_TICKS);
        assert!(can_show_catching_up(seconds(3), most_ticks(seconds(2))));
        // 恢复用去 3 秒时，补算停下的 2 秒也不会超出上限。
        assert!(!can_show_catching_up(seconds(2), most_ticks(seconds(3))));
    }
}
