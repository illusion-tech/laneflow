//! 在无界面 Chrome 中打开构建出的页面，确认演示、哈希核对、复制按钮、语言切换与 404 页面在页面自己的
//! 安全策略下可用。

use std::fs;
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// 带锚点打开，使核对的图表位于屏幕内而自动运行。
const PAGES: [&str; 2] = ["/#same", "/zh/#same"];
/// 没有演示的页面，脚本只负责显示复制按钮。
const GUIDES: [&str; 2] = ["/get-started/", "/zh/get-started/"];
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
const PLAY: &str = "[data-part=\"play\"]";
/// 首屏底部的控件。2026-12-26 以前的制品没有这个元素。
const DOCK: &str = "[data-part=\"dock\"]";
/// 演示推进到的步数。2026-12-26 以前的制品没有这个属性，写在控件旁的文字里；回退到它们时也要核对。
const TICK: &str = "data-tick";
const PROGRESS: &str = "[data-part=\"progress\"]";
/// 换主题的按钮，选择保存在浏览器中，由 `<head>` 中的脚本在显示页面之前应用。2026-12-26 以前的制品
/// 没有这个按钮。
const THEME: &str = "[data-part=\"theme\"]";
const CHOSEN_THEME: &str = "data-theme";
/// WebDriver 中的回车键。
const ENTER: &str = "\u{e007}";
/// 超过页面高度的滚动距离：正数到底部，演示移出屏幕；负数回到顶部。
const WHOLE_PAGE: i32 = 20_000;
/// 默认窗口的高度随 Chrome 版本与平台变化。图表须完整显示，核对才会一直运行。
const WINDOW: (u32, u32) = (1280, 1200);
/// 核对时钟时用较小的窗口，在处理器上绘制得快一些，量出的可见时间更准。
const CLOCK_WINDOW: (u32, u32) = (500, 600);
/// 横放的手机与小屏手机。窗口的高度含浏览器自身的界面，页面可见的部分约少 200 像素。
const SMALL_WINDOWS: [(u32, u32); 2] = [(844, 560), (500, 750)];
const STARTUP: Duration = Duration::from_secs(30);
/// 核对推进 6000 拍，通常在两秒内完成；负载较高的 CI 机器需要余量。
const DEADLINE: Duration = Duration::from_secs(90);
const POLL: Duration = Duration::from_millis(200);
/// 演示一拍的时长。
const TICK_MS: u128 = 16;
/// 隐藏标签页与移出屏幕的时长，远大于命令往返与一帧最多推进的 12 拍。
const HIDDEN: Duration = Duration::from_secs(2);
/// 恢复后留出的时间，让恢复后的第一帧发生。
const RESUMED: Duration = Duration::from_millis(100);
/// 移出屏幕后，浏览器在随后的一两帧内才通知页面。
const NOTICE_MS: u128 = 200;

pub(super) fn check(dist: &Path) -> Result<(), String> {
    let gate = Arc::new(Mutex::new(()));
    let port =
        serve(dist.to_owned(), &gate).map_err(|error| format!("无法提供网站文件: {error}"))?;
    let driver = Driver::start()?;
    let (width, height) = WINDOW;
    let window = format!("--window-size={width},{height}");
    // 首页的画面需要 WebGL。核对环境没有显卡，由 SwiftShader 在处理器上绘制，因此把像素减少到四分之一；
    // 页面的排版不变。
    let options = json!({ "args": [
        "--headless=new", "--disable-gpu", "--enable-unsafe-swiftshader",
        "--force-device-scale-factor=0.5", "--no-sandbox", window,
    ]});
    let created = driver.request(
        "POST",
        "/session",
        &json!({ "capabilities": { "alwaysMatch": {
            "browserName": "chrome",
            "goog:chromeOptions": options,
            "goog:loggingPrefs": { "browser": "ALL" },
        }}}),
    )?;
    let id = created["sessionId"]
        .as_str()
        .ok_or_else(|| format!("ChromeDriver 没有返回会话: {created}"))?;
    let browser = Browser {
        driver: &driver,
        session: format!("/session/{id}"),
    };
    let result = PAGES
        .iter()
        .try_for_each(|page| check_page(&browser, &gate, port, page))
        .and_then(|()| check_clock(&browser))
        .and_then(|()| check_controls(&browser))
        .and_then(|()| {
            GUIDES
                .iter()
                .try_for_each(|page| check_guide(&browser, port, page))
        })
        .and_then(|()| check_theme(&browser, port))
        .and_then(|()| check_navigation(&browser, &gate, port))
        .and_then(|()| check_live_language(&browser, &gate, port));
    // 关闭会话才会结束浏览器进程。
    let closed = browser.command("DELETE", "", &json!({}));
    result.and(closed.map(|_| ()))
}

fn check_page(
    browser: &Browser<'_>,
    gate: &Mutex<()>,
    port: u16,
    page: &str,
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
    println!("`{page}`：演示正在播放，浏览器与原生程序的哈希一致");
    Ok(())
}

fn check_guide(browser: &Browser<'_>, port: u16, page: &str) -> Result<(), String> {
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
    println!("`{page}`：复制按钮已显示，没有脚本错误");
    Ok(())
}

/// 首屏停留在窗口中，控件若落在窗口之外，访客滚动也看不到它们。接着 `check_clock` 使用同一页，此时
/// 演示已暂停，页面在顶部。
fn check_controls(browser: &Browser<'_>) -> Result<(), String> {
    let Ok(dock) = browser.find(DOCK) else {
        println!("页面的控件不在首屏底部，不核对位置");
        return Ok(());
    };
    let page = browser.find("html")?;
    for window in SMALL_WINDOWS {
        browser.resize(window)?;
        let rect = browser.command("GET", &format!("{dock}/rect"), &json!({}))?;
        let visible = format!("{page}/property/clientHeight");
        let visible = browser.command("GET", &visible, &json!({}))?;
        let [top, height, visible] =
            [&rect["y"], &rect["height"], &visible].map(|value| value.as_f64().unwrap_or(f64::NAN));
        // 读不到数值时，比较的结果为假。
        let is_inside = height > 0.0 && top >= 0.0 && top + height <= visible;
        if !is_inside {
            return Err(format!(
                "窗口为 {window:?} 时，控件应在可见的 {visible} 像素以内，实际位于 {rect}"
            ));
        }
    }
    println!("手机横放与小屏手机上，首屏的控件都在窗口内");
    Ok(())
}

/// 选过的主题在重新打开页面后仍然有效。
fn check_theme(browser: &Browser<'_>, port: u16) -> Result<(), String> {
    let page = format!("http://127.0.0.1:{port}{}", GUIDES[0]);
    browser.open(&page)?;
    let Ok(button) = browser.find(THEME) else {
        println!("页面没有换主题的按钮，不核对主题");
        return Ok(());
    };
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
    println!("换主题后重新打开页面，仍是选过的主题");
    Ok(())
}

/// 每页都可以打开另一种语言的页面；不存在的地址显示 404 页面。首页的演示还没有取到，不占用处理器。
fn check_navigation(browser: &Browser<'_>, gate: &Mutex<()>, port: u16) -> Result<(), String> {
    let origin = format!("http://127.0.0.1:{port}");
    let held = gate.lock().map_err(|error| error.to_string())?;
    for (page, translated) in TRANSLATIONS {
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
    println!("每页都可以切换语言，不存在的地址显示 404 页面");
    Ok(())
}

/// 首页的演示正在播放时，就地换成另一种语言（docs/design/website.md §5.3）：不重新载入，模拟接着运行，
/// 文字与地址和直接打开译文相同。
fn check_live_language(browser: &Browser<'_>, gate: &Mutex<()>, port: u16) -> Result<(), String> {
    let origin = format!("http://127.0.0.1:{port}");
    let (page, translated) = TRANSLATIONS[0];
    let address = format!("{origin}{translated}");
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
    let Some(before) = browser.attribute(&hero, TICK)? else {
        println!("页面不就地换语言，不核对");
        return Ok(());
    };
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
    let (reached, state, after) = (browser.address()?, browser.state(&hero)?, browser.step()?);
    let before = first_number(&before).unwrap_or(u64::MAX);
    let errors = browser.errors()?;
    if reached != address || state != "live" || after < before || !errors.is_empty() {
        return Err(format!(
            "就地换语言后，地址应为 {address}，实际为 {reached}；演示状态为 {state}，第 {before} 步变为第 {after} 步\n{errors}"
        ));
    }
    println!("演示播放时就地换语言，模拟接着运行，由第 {before} 步到第 {after} 步");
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

/// 演示只按访客看得见的时间推进（docs/design/website.md §5.3）。暂停时页面写出准确的步数，
/// 与从外部量得的可见时间比较；外部时间包含命令的往返，因此是推进量的上限。
///
/// 能发现补算整段隐藏时间的错误。页面每帧最多推进 12 拍，恢复时多出这一帧以内的偏差小于往返
/// 时间，在这里看不出来。
fn check_clock(browser: &Browser<'_>) -> Result<(), String> {
    browser.resize(CLOCK_WINDOW)?;
    browser.scroll(-WHOLE_PAGE)?;
    let play = browser.find(PLAY)?;
    // 第一次按下使按钮获得焦点，之后只需发送按键。
    browser.press(&play)?;
    let paused = browser.step()?;
    browser.minimise()?;
    thread::sleep(HIDDEN);
    browser.resize(CLOCK_WINDOW)?;
    thread::sleep(RESUMED);
    let step = browser.step()?;
    if step != paused {
        return Err(format!(
            "手工暂停后演示仍在推进：第 {paused} 步变为第 {step} 步"
        ));
    }

    let start = Instant::now();
    browser.strike()?;
    browser.minimise()?;
    let mut visible = start.elapsed();
    thread::sleep(HIDDEN);
    let start = Instant::now();
    browser.resize(CLOCK_WINDOW)?;
    thread::sleep(RESUMED);
    browser.strike()?;
    visible += start.elapsed();
    let hidden = browser.step()?;
    check_advance("隐藏标签页后恢复", hidden - step, visible.as_millis())?;

    let start = Instant::now();
    browser.strike()?;
    browser.scroll(WHOLE_PAGE)?;
    let mut visible = start.elapsed();
    thread::sleep(HIDDEN);
    let start = Instant::now();
    browser.scroll(-WHOLE_PAGE)?;
    thread::sleep(RESUMED);
    browser.strike()?;
    visible += start.elapsed();
    check_advance(
        "移出屏幕后移回",
        browser.step()? - hidden,
        visible.as_millis() + NOTICE_MS,
    )
}

fn check_advance(action: &str, ticks: u64, visible: u128) -> Result<(), String> {
    let limit = visible / TICK_MS;
    if ticks == 0 {
        return Err(format!("{action}：演示没有推进"));
    }
    if u128::from(ticks) > limit {
        return Err(format!(
            "{action}：演示推进了 {ticks} 步，超过可见的 {visible} 毫秒对应的 {limit} 步"
        ));
    }
    println!("{action}：演示推进了 {ticks} 步，没有超过可见时间对应的 {limit} 步");
    Ok(())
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

/// 一个浏览器会话。只用选择器与标准的 WebDriver 命令，不向页面注入脚本。
struct Browser<'a> {
    driver: &'a Driver,
    session: String,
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

    /// 页面脚本写在演示区域上的状态。
    fn state(&self, element: &str) -> Result<String, String> {
        let state = self.attribute(element, "data-state")?;
        Ok(state.unwrap_or_default())
    }

    fn attribute(&self, element: &str, name: &str) -> Result<Option<String>, String> {
        let value = self.command("GET", &format!("{element}/attribute/{name}"), &json!({}))?;
        Ok(value.as_str().map(str::to_owned))
    }

    /// 元素显示出来的文字。
    fn text(&self, element: &str) -> Result<String, String> {
        let text = self.command("GET", &format!("{element}/text"), &json!({}))?;
        Ok(text.as_str().unwrap_or_default().to_owned())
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
        let mut rect = self.command("GET", &format!("{element}/rect"), &json!({}))?;
        Ok(rect["y"].take())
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

    /// 向已有焦点的元素发送回车键。`press` 要先确认按钮可以按下，与页面往返几十次，画面播放时每次都要
    /// 等一帧。
    fn strike(&self) -> Result<(), String> {
        let keys = ["keyDown", "keyUp"].map(|kind| json!({ "type": kind, "value": ENTER }));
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

    fn step(&self) -> Result<u64, String> {
        let hero = self.find(HERO)?;
        let text = match self.attribute(&hero, TICK)? {
            Some(tick) => tick,
            None => self.text(&self.find(PROGRESS)?)?,
        };
        first_number(&text).ok_or_else(|| format!("读不出演示的步数: {text}"))
    }

    /// 最小化的窗口与切到后台的标签页一样，`document.visibilityState` 为 `hidden`。
    fn minimise(&self) -> Result<(), String> {
        self.command("POST", "/window/minimize", &json!({}))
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

/// 在本机端口上提供静态目录，直到检查结束。只实现浏览器读取文件所需的部分，不存在的地址与
/// GitHub Pages 一样返回 `404.html`。`gate` 被占用时，`.wasm` 的请求一直等待。
fn serve(dist: PathBuf, gate: &Arc<Mutex<()>>) -> io::Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    let gate = Arc::clone(gate);
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (dist, gate) = (dist.clone(), Arc::clone(&gate));
            // 浏览器会预先打开暂时不用的连接，每个连接单独处理。
            thread::spawn(move || respond(&stream, &dist, &gate));
        }
    });
    Ok(port)
}

fn respond(mut stream: &TcpStream, dist: &Path, gate: &Mutex<()>) -> io::Result<()> {
    let mut lines = BufReader::new(stream).lines();
    let request = lines.next().unwrap_or_else(|| Ok(String::new()))?;
    for line in lines {
        if line?.is_empty() {
            break;
        }
    }
    let path = request.split_whitespace().nth(1).unwrap_or_default();
    let mut file = dist.join(path.trim_start_matches('/'));
    if path.ends_with('/') {
        file.push("index.html");
    }
    let (status, content) = match fs::read(&file) {
        Ok(content) => ("200 OK", content),
        Err(_) => {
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
            drop(gate.lock());
            "application/wasm"
        }
        Some("webp") => "image/webp",
        Some("woff2") => "font/woff2",
        _ => "application/octet-stream",
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n",
        content.len()
    )?;
    stream.write_all(&content)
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
    fn advance_is_limited_by_the_visible_time() {
        assert!(check_advance("", 62, 1_000).is_ok());
        assert!(check_advance("", 63, 1_000).is_err());
        assert!(check_advance("", 0, 1_000).is_err());
    }
}
