//! 在无界面 Chrome 中打开构建出的首页，确认演示与哈希核对在页面自己的安全策略下运行。

use std::fs;
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// 带锚点打开，使核对的图表位于屏幕内而自动运行。
const PAGES: [&str; 2] = ["/#same", "/zh/#same"];
/// 页面脚本写在两个演示区域上的状态：首屏正在播放，核对结果一致。
const STATES: &str = "return ['hero', 'check'].map((name) => \
                      document.querySelector(`[data-demo=\"${name}\"]`)?.dataset.state)";
/// 核对区域在演示加载前后的位置。控件出现时推开下方内容，会让访客失去正在看的位置，也会把
/// 图表推出屏幕，使核对停下。
const OFFSETS: &str = "const hero = document.querySelector('[data-demo=\"hero\"]'); \
                       return ['still', 'live'].map((state) => { \
                       hero.dataset.state = state; \
                       return document.querySelector('#same').offsetTop; })";
/// 默认窗口的高度随 Chrome 版本与平台变化。图表须完整显示，核对才会一直运行。
const WINDOW: &str = "--window-size=1280,1200";
const STARTUP: Duration = Duration::from_secs(30);
/// 核对推进 6000 拍，通常在两秒内完成；负载较高的 CI 机器需要余量。
const DEADLINE: Duration = Duration::from_secs(90);
const POLL: Duration = Duration::from_millis(200);

pub(super) fn check(dist: &Path) -> Result<(), String> {
    let port = serve(dist.to_owned()).map_err(|error| format!("无法提供网站文件: {error}"))?;
    let driver = Driver::start()?;
    let options = json!({ "args": ["--headless=new", "--disable-gpu", "--no-sandbox", WINDOW] });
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
    let session = format!("/session/{id}");
    let result = PAGES
        .iter()
        .try_for_each(|page| check_page(&driver, &session, port, page));
    // 关闭会话才会结束浏览器进程。
    let closed = driver.request("DELETE", &session, &json!({}));
    result.and(closed.map(|_| ()))
}

fn check_page(driver: &Driver, session: &str, port: u16, page: &str) -> Result<(), String> {
    let url = format!("http://127.0.0.1:{port}{page}");
    driver.request("POST", &format!("{session}/url"), &json!({ "url": url }))?;
    let script = json!({ "script": STATES, "args": [] });
    let start = Instant::now();
    let states = loop {
        let states = driver.request("POST", &format!("{session}/execute/sync"), &script)?;
        let settled = ["match", "mismatch", "failed"].map(Value::from);
        if settled.contains(&states[1]) || start.elapsed() > DEADLINE {
            break states;
        }
        thread::sleep(POLL);
    };
    // 被安全策略拦下的内容与脚本错误都在控制台里。
    let log = driver.request(
        "POST",
        &format!("{session}/se/log"),
        &json!({ "type": "browser" }),
    )?;
    let errors: Vec<_> = log
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| entry["level"] == "SEVERE")
        .filter_map(|entry| entry["message"].as_str())
        .collect();
    if states != json!(["live", "match"]) || !errors.is_empty() {
        return Err(format!(
            "`{page}` 的演示状态应为 [\"live\",\"match\"]，实际为 {states}\n{}",
            errors.join("\n")
        ));
    }
    let script = json!({ "script": OFFSETS, "args": [] });
    let offsets = driver.request("POST", &format!("{session}/execute/sync"), &script)?;
    if offsets[0].is_null() || offsets[0] != offsets[1] {
        return Err(format!(
            "`{page}` 的演示加载完成后推开了下方内容：#same 加载前后的位置为 {offsets}"
        ));
    }
    println!("`{page}`：演示正在播放，浏览器与原生程序的哈希一致");
    Ok(())
}

/// 在本机端口上提供静态目录，直到检查结束。只实现浏览器读取文件所需的部分。
fn serve(dist: PathBuf) -> io::Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let dist = dist.clone();
            // 浏览器会预先打开暂时不用的连接，每个连接单独处理。
            thread::spawn(move || respond(&stream, &dist));
        }
    });
    Ok(port)
}

fn respond(mut stream: &TcpStream, dist: &Path) -> io::Result<()> {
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
        Err(_) => ("404 Not Found", Vec::new()),
    };
    // 浏览器只执行类型正确的脚本，流式编译也要求 `.wasm` 的类型正确。
    let kind = match file.extension().and_then(|extension| extension.to_str()) {
        Some("html") => "text/html; charset=utf-8",
        Some("css") => "text/css",
        Some("js") => "text/javascript",
        Some("svg") => "image/svg+xml",
        Some("wasm") => "application/wasm",
        Some("webp") => "image/webp",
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
