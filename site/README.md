# 官网

LaneFlow 官网的源码，使用 Astro 与 Starlight，输出纯静态文件。目前有双语的首页、上手页、示例页、架构页、
能力与限制页，以及 404 页面。设计、语言边界与发布方式见[对外网站设计][website]，npm 依赖的规则见
[依赖安全基线][dependency-security]第 9 节。

## 准备

- `.node-version` 中的 Node，以及随它提供的 npm；
- 构建首页演示所需的 Rust 目标与 `wasm-bindgen` 命令行工具，见[首页演示][web-demo]；
- 只有完整核对需要 Chrome 与同版本的 ChromeDriver。ChromeDriver 不在 `PATH` 中时，用环境变量
  `CHROMEDRIVER` 指定。

## 开发

先在仓库根目录构建演示，并写出页脚显示的源码提交。页面从 `target/site/` 读取它们：

```powershell
cargo run --locked -p xtask -- build-web-demo
```

再在 `site/` 中安装依赖并启动开发服务器：

```powershell
npm ci --ignore-scripts
npm run dev
```

`npm run check` 检查类型，`npm run build` 只构建页面。

## 核对与预览

在仓库根目录执行与 CI 相同的完整核对。它重新安装依赖、构建演示与网站、生成第三方声明，并核对
`site/dist/` 中的全部文件：

```powershell
cargo run --locked -p xtask -- check-site
```

之后在 `site/` 中执行 `npm run preview`，用本地静态服务器查看这份构建结果。直接打开 HTML 文件不能运行
演示。

`Site checks` 通过后，PR 的构建结果作为产物 `site` 保留 7 天。在 `site/` 中安装依赖，再删除旧的 `dist/`，
下载并查看，`<运行>` 是该 PR 的 CI 运行 ID：

```powershell
gh run download <运行> --name site --dir dist
npm run preview
```

发布与回退见[发布与回退官网][release]。

## 内容

| 路径              | 内容                                                                   |
| ----------------- | ---------------------------------------------------------------------- |
| `src/home/`       | 首页模板与文案；两种语言写在同一个 `copy.ts` 中，须同时修改            |
| `src/board/`      | 俯视的路口：一张底图与上面的车辆，用于首页的重放演示与架构页的单步慢放 |
| `src/examples/`   | 示例页：文案、录屏的参数与播放器；两种语言写在同一个 `copy.ts` 中      |
| `src/reference/`  | 架构页、能力与限制页：模板与文案；两种语言写在同一个文件中，须同时修改 |
| `src/street/`     | 首页的街景：建筑、车辆、灯光、镜头、玻璃面板与主题切换的绘制           |
| `src/optics/`     | 全站的玻璃与引力波：把页面重画成图，再用着色器弯折                     |
| `src/studio/`     | 插图的拍摄参数与拍摄页面，只在开发服务器上有                           |
| `src/styles/`     | 全站共用的样式；只属于一个部件的样式写在该部件的 `<style>` 中          |
| `src/pages/`      | 网址入口；上手页的两种语言各写在自己的文件中，须同时修改               |
| `src/layouts/`    | 各页共用的页首、页尾、命令块与代码高亮                                 |
| `src/commands.ts` | 页面给出的命令                                                         |
| `src/demo/`       | 演示：装载、时钟、控件、重放与哈希核对；交通状态全部来自演示 crate     |
| `src/scripts/`    | 各页共用的脚本：明暗主题、切换语言、复制按钮与预先下载                 |
| `src/assets/`     | 静态画面、分享图、插图、打包后的车辆模型，以及示例的录屏与画面         |
| `src/fonts/`      | 字体的子集与许可证原文                                                 |
| `build/`          | 构建插件：记录输出文件的来源、删除没有用到的文件、裁剪 three.js 等     |

- 页面用到的素材与脚本须经构建工具引用。放进 `public/` 的文件没有来源记录，核对会失败。
- 网站链接到的仓库文件登记在 `src/documents.json` 中。移动这些文件时须同时更新，`check-docs` 会核对。
- 修改命令、操作方法或接入步骤后，按[对外网站设计][website]第 6.1 节实际做一遍。
- 从 npm 包引入会打包进页面的代码时，在 `xtask/data/site.toml` 中登记核对记录；其中取自他处而保留的代码，连同
  许可证原文一并登记。
- 品牌标记直接引用 `assets/brand/`，不复制。
- 部件的 `<style>` 中不使用嵌套的选择器，Astro 不会为里面的规则限定范围；选择子部件中的元素时用 `:global()`。

## 着色器

着色器用 GLSL 书写：街景的光影在 `src/street/shaders/` 中，只允许用于首页场景；玻璃与引力波在
`src/optics/shaders/` 中，街景也使用其中的公共部分。允许的范围见[对外网站设计][website]第 4 节。
升级 three.js 时，`build/three.ts` 要删去的片段如果找不到，构建会失败，须重新核对其中取自他处的代码，再更新
`xtask/data/site.toml` 中的记录。

## 玻璃与引力波

浏览器不允许网页读取屏幕上的像素，因此 `src/optics/paint.ts` 按元素的位置与样式，把页面重画到画布上，再交给着色器
弯折。它只支持本站已经用到的样式。使用新的渐变、遮罩或层叠方式之后，启动开发服务器，在受影响页面的地址后面加上
`?painted`，按 P 键盖上重画的页面，再按一次撤去。浅色与深色各比较一次，两者应当看不出区别。

给元素加上 `data-glass`，它就由玻璃绘制。画布是该元素的最后一个子节点，因此脚本修改其中的文字时，只改文字节点，不设置
`textContent`。玻璃背后的画面会变化时，标上 `data-backdrop`，变化期间再加上 `data-moving`，玻璃才会逐帧重画。页首与
打开的菜单盖在这样的画面或播放中的录屏上时也会更新，占用的时间有上限（`src/optics/live.ts`）。

## 更新插图

`src/assets/art/` 与 `src/assets/board/` 中的图由首页的街景拍成，参数写在 `src/studio/shots.ts` 中。修改街景的绘制、
车辆模型或路口的布局后重拍：

1. 启动开发服务器，用支持 WebGL 2 的浏览器打开 `/studio`。每个文件有一个按钮，按下后拍摄并下载，图片为 PNG，大小
   已经是最终的大小。
2. 转为 WebP，替换同名文件。`art/` 用质量 80，`board/` 中的 `ground-*` 用质量 74，`cars-*` 用质量 86：

   ```powershell
   ffmpeg -i build-1-light.png -c:v libwebp -quality 80 site/src/assets/art/build-1-light.webp
   ```

3. `steps.json` 是架构页单步慢放使用的车辆位置，直接替换，不需要转换。

## 更新静态画面

静态画面是首页自己绘制的一帧：`model-*` 是没有车辆的沙盘，在街景出现之前显示；`street-*` 有车辆，在演示无法
运行时显示。修改场景的绘制后须重新截取，否则街景出现时画面会跳变。

1. 构建并预览网站，在 Chrome 开发者工具的 Rendering 面板中，把 `prefers-reduced-motion` 设为 `reduce`。
   页面会停在第 1600 步。
2. 按下表设定窗口、设备像素比与主题。截取 `model-*` 时，另在 Network 面板把网速限制为 100 kbit/s 并停用缓存，
   街景出现之后、车流出现之前有一分多钟。
3. 给 `.rail` 与 `.interface` 两个元素加上 `transform: translateX(-300vw)`，把文字与玻璃面板移出画面，再滚动一下
   使画面重绘。
4. 截取窗口画面，`model-*` 再按表中的范围裁剪，转为 WebP，替换 `src/assets/` 中的同名文件。`model-*` 用质量 84，
   其余用质量 88。

| 文件                       | 窗口      | 设备像素比 | 主题 |
| -------------------------- | --------- | ---------- | ---- |
| `model-day.webp`           | 1600×1000 | 2          | 浅色 |
| `model-night.webp`         | 1600×1000 | 2          | 深色 |
| `model-day-narrow.webp`    | 760×890   | 2          | 浅色 |
| `model-night-narrow.webp`  | 760×890   | 2          | 深色 |
| `street-day.webp`          | 1440×900  | 1.5        | 浅色 |
| `street-night.webp`        | 1440×900  | 1.5        | 深色 |
| `street-day-narrow.webp`   | 390×844   | 2          | 浅色 |
| `street-night-narrow.webp` | 390×844   | 2          | 深色 |
| `social.webp`              | 1200×630  | 1          | 浅色 |

`model-*` 裁剪的范围是页面上显示它的地方，即 `.preview::before` 的位置与大小。中文页面在上述窗口中，宽的一张从
(534, 585) 起，大小为 2132×1370 像素，缩小到宽 1800 像素；窄的一张从 (37, 487) 起，大小为 1445×1138 像素，缩小到宽
1400 像素。

`social.webp` 是链接分享时显示的图，截取前把视角切换到“街口”。

## 更新示例的录屏与画面

示例程序自己逐帧存图，再用 ffmpeg 合成，不需要录屏软件，机器快慢也不影响结果。示例的画面、按键或场景有变化时，
重新录制受影响的几段；起止与按键写在 `src/examples/clips.ts` 中，页面也从那里读取每一步的时刻，因此命令须与它一致。
从起点起每 2 拍存一张，按键须落在存图的那一拍上，那一张就是按下之后的画面。目录须是新的或空的，否则示例不会开始，
以免上一次多出的画面接在后面。
在仓库根目录执行，下面是深色的一段：

```powershell
cargo run --locked -p laneflow-bevy --example culling_extraction --features native-example -- --look dark --record target/site/culling-dark --ticks 2600..3350 --press 2726:F --press 2760:2 --press 3100:F
ffmpeg -framerate 125/4 -i target/site/culling-dark/%05d.png -vf "scale=1600:-2:flags=lanczos:out_range=tv:out_color_matrix=bt709,format=yuv420p" -c:v libx264 -preset veryslow -crf 23 -g 125 -color_range tv -colorspace bt709 -color_primaries bt709 -color_trc bt709 -movflags +faststart site/src/assets/examples/culling-dark.mp4
ffmpeg -i target/site/culling-dark/00000.png -vf scale=1600:-2:flags=lanczos -c:v libwebp -quality 86 site/src/assets/examples/culling-dark.webp
```

其余四个示例只有静态画面，录一张即可，宽 1280 像素：

| 文件           | 示例                 | 参数                                |
| -------------- | -------------------- | ----------------------------------- |
| `quickstart-*` | `quickstart`         | `--ticks 1200..1202`                |
| `corridor-*`   | `corridor_traffic`   | `--vehicles 200 --ticks 3000..3002` |
| `parking-*`    | `parking_lifecycle`  | `--ticks 1500..1502`                |
| `section-*`    | `road_cross_section` | `--ticks 0..2`                      |

## 更新字体

两款字体只保留用到的字。中文分为两个文件：`noto-sans-sc.woff2` 是首页用到的字，`noto-sans-sc-more.woff2` 是其余页面
才用到的字，首页不下载它。文案用了新的汉字时，`check-site` 会列出缺少的字，这时须重新生成其中一个文件：

1. 从 `xtask/data/site.toml` 中写明的来源取得上游字体，核对它的 SHA-256。
2. 把缺少的字加入该文件的 `characters`，用 fonttools（需要 `brotli`）生成子集：

   ```powershell
   fonttools varLib.instancer "NotoSansSC[wght].ttf" wght=400:700 -o sc.ttf
   pyftsubset sc.ttf --text-file=characters.txt --flavor=woff2 --layout-features=kern,liga,locl --output-file=noto-sans-sc.woff2
   ```

3. 替换 `src/fonts/` 中的文件，并更新登记的摘要。修改 `noto-sans-sc-more.woff2` 时，还须把 `src/styles/fonts.css` 中它的
   `unicode-range` 改为同样的字。

Overpass 保留的范围固定，修改文案时不必重新生成。它的子集用下面的命令生成：

```powershell
pyftsubset "Overpass[wght].ttf" --unicodes=U+20-7E,U+A0-FF,U+2010-2027,U+2030-203A,U+2190-2193,U+2212 --flavor=woff2 --layout-features=kern,liga,locl,tnum --output-file=overpass.woff2
```

## 更新车辆模型

五款车由维护者制作，仓库只保存打包后的 `src/assets/vehicles.bin`，不保存模型源文件。取得源文件后，
在仓库根目录重新打包：

```powershell
cargo run --release --locked -p xtask -- pack-vehicles <车辆模型目录>
```

[website]: ../docs/design/website.md
[dependency-security]: ../docs/governance/dependency-security.md
[web-demo]: ../tools/laneflow-web-demo/README.md
[release]: ../docs/guides/website-release.md
