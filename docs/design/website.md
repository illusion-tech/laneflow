+++
schema_version = 1
id = "design-website"
kind = "design"
status = "accepted"
revised_date = "2026-12-26"
decision_date = "2026-12-25"
summary = "规定对外网站的技术栈、浏览器演示、语言边界、内容来源、检查接线与托管。"
scope = "site/ 站点源码、首页浏览器演示、站点构建产物与发布渠道；不改变 Runtime、Compiler 或 Adapter 的产品合同。"
applicability = "#applicability"
issues = ["https://github.com/illusion-tech/laneflow/issues/1574", "https://github.com/illusion-tech/laneflow/issues/1575", "https://github.com/illusion-tech/laneflow/issues/1580", "https://github.com/illusion-tech/laneflow/issues/1873"]
related = ["reference-document-metadata", "governance-code-language-policy", "governance-dependency-security", "governance-security-scanning", "design-ci-affected-verification-plan", "adr-0002", "adr-0003", "adr-0028", "adr-0033"]
+++

# 对外网站

<a id="applicability"></a>
## 适用边界与依据

本文是 [#1574][issue-1574] 的设计，维护者于 2026-12-25 接受，2026-12-26 补充接受首页街景的绘制方式、
着色器语言与字体。演示 crate、双语首页与上手页、两项检查、发布与域名已经实施，文档门户与 API 文档尚未实施，
进度见第 10 节。第 11 节是实施前在仓库外试验的结果。

本文约束 [#1873][issue-1873]、[#1575][issue-1575]、[#1579][issue-1579]、
[#1580][issue-1580] 与 [#1581][issue-1581]。公开 crate、平台和 feature 的支持范围由
[#1327][issue-1327] 与 [#1329][issue-1329] 决定，本文只规定网站怎样引用它们。

## 1. 目标与非目标

网站的门面是一个能实时运行的首页：LaneFlow 在访客的浏览器里推进信号走廊场景。首页与
上手页先于首次 Alpha 上线，文档门户随后补上。文案暂按准备把 LaneFlow 接入自己引擎的游戏与引擎开发者书写。

本设计不提供：

- 可编辑路网或可切换场景的演练场，这属于 [#1582][issue-1582]；
- 浏览器平台的支持承诺，或跨平台确定性承诺；
- 历史版本文档归档、评论、表单、账号与访问统计；
- 第二份元数据、术语、支持范围或 API 签名清单。

## 2. 已裁定的选择

| 事项           | 结论                                                                  | 主要理由                                                  | 未采用                                            |
| -------------- | --------------------------------------------------------------------- | --------------------------------------------------------- | ------------------------------------------------- |
| 托管平台       | GitHub Pages                                                          | 不保存部署令牌，首版只有静态首页                          | Cloudflare Pages、Cloudflare Workers，见第 9.3 节 |
| 域名           | `laneflow.dev`                                                        | 简短，专用于本项目，不影响公司邮箱与官网的解析            | 公司域名的子域名 `laneflow.illusiontech.cn`       |
| 网页部分的语言 | `site/` 内使用 TypeScript、Astro、MDX 与 CSS，首页街景的着色器用 GLSL | 站点框架与浏览器接口都以它们为原生语言；模拟仍全部是 Rust | 用 Rust 经 `web-sys` 绘制画布，见第 4 节          |
| 首页街景的绘制 | three.js（MIT），使用 WebGL 2                                         | 光照、阴影与材质有成熟实现，可以只打包用到的部分          | 自行编写 WebGL 渲染器；二维画布，画不出光影       |
| 首页字体       | 随站点提供 Overpass 与 Noto Sans SC 的子集（OFL-1.1）                 | 各系统上的标题粗细与字宽一致，不向第三方请求字体          | 只用系统字体                                      |
| npm 许可证范围 | 随网站分发的内容沿用现有允许列表；只在构建时使用的包另列范围          | 构建链含 MPL-2.0 与 LGPL-3.0 的包，原规则会默认阻断       | 改用不依赖 Node 的站点工具，放弃 Starlight        |
| 演示体积上限   | `.wasm` 与接口文件按 gzip 9 级合计不超过 1,000,000 字节               | GitHub Pages 用 gzip 传输，这个数字接近访客的实际下载量   | 不设上限，只记录体积                              |

## 3. 组成与目录

| 路径                       | 语言                         | 内容                                                                 |
| -------------------------- | ---------------------------- | -------------------------------------------------------------------- |
| `site/`                    | TypeScript、Astro、CSS、GLSL | 首页、上手页、街景绘制、文档门户、内容适配、前端依赖与锁文件         |
| `tools/laneflow-web-demo/` | Rust                         | 演示 crate：装载走廊场景、固定步进、输出位姿、灯色与哈希             |
| `xtask/`                   | Rust                         | 演示与网站的构建核对，车辆模型的打包；文档目录导出沿用 `export-docs` |
| `.github/workflows/`       | YAML 与少量命令              | 构建、检查与发布的编排                                               |
| `target/site/`             | 生成物，不入库               | `wasm-bindgen` 接口、`.wasm`、原生哈希与文件来源记录                 |

构建、预览与核对命令见[站点说明][site-readme]，发布与回退的操作步骤见[发布与回退官网][release-guide]。

站点使用 Astro 与 Starlight，输出纯静态文件，没有服务端代码。首页是普通 Astro 页面，不套用
Starlight 的文档页模板；文档页使用 Starlight 的导航、搜索与双语机制。上手页先于文档门户上线，也是普通
Astro 页面，与首页共用页首和页尾。文档门户上线时可以改用文档页模板，网址不变。

比较过的其他方案：

- **Zola**：单个 Rust 程序，不引入 Node。双语回退、文档导航、搜索界面都要自行编写，首页的
  浏览器脚本仍然需要 JavaScript 或 TypeScript。
- **mdBook**：适合一本书式的手册，不适合首页、示例画廊与双语入口。

Node 不是 Cargo 构建、测试或运行的前置条件。没有安装 Node 的开发者不受影响，直到他们修改
`site/`。

## 4. 语言边界

[代码语言立项审查][code-language-policy]要求非 Rust 代码在入库前取得接受结论。审查记录与接受结论
在 [#1574][issue-1574]，GLSL 的补充审查在 [#1575][issue-1575]。接受的范围如下，超出范围须先补充审查。

| 用途                       | 语言                 | 路径                       | 不允许                                       |
| -------------------------- | -------------------- | -------------------------- | -------------------------------------------- |
| 页面、样式与文案           | Astro、MDX、CSS      | `site/`                    | 在正式 `docs/` 中写框架组件                  |
| 画布绘制与演示控制         | TypeScript           | `site/`                    | 交通规则、车辆推进、路权或确定性相关的计算   |
| 首页街景的光影着色器       | GLSL                 | `site/src/street/shaders/` | 用于其他页面或用途，或计算交通状态           |
| 文档目录的加载、路由与渲染 | TypeScript           | `site/`                    | 解析 TOML 页头，或自行判断文档状态与支持范围 |
| 构建、检查与发布编排       | YAML 与工具调用      | `.github/workflows/`       | 可以放进 `xtask` 的校验逻辑                  |
| `wasm-bindgen` 生成的接口  | JavaScript、类型声明 | `target/site/`，不入库     | 手工修改后提交                               |

- **扫描。** CodeQL 官方列出的扩展名不含 `.astro`。画布绘制、演示控制与内容适配的逻辑写在 `.ts` 文件中，
  `.astro` 只保留模板和对它们的引用。
- **必要性。** 浏览器只能经 JavaScript 装载 WebAssembly 并操作页面。用 Rust 经 `web-sys` 绘制
  画布可行，但每次绘制调用都要跨越接口，绘制代码与页面样式也无法一起预览。画面不参与模拟，
  用 TypeScript 不影响 LaneFlow 的行为。
- **着色器。** WebGL 只接受 GLSL 着色器，没有可以改用的语言。着色器只决定画面的光影，位置、朝向、速度与灯色
  由 TypeScript 从演示 crate 的输出传入。TypeScript 只向着色器写入常量，不写着色器代码。CodeQL 不分析
  GLSL；它在图形处理器上运行，不能访问网络与页面。
- **责任。** 文档与 CI 维护者负责 `site/`。
- **退出。** 更换站点框架时删除 `site/` 的旧适配、依赖与检查，不保留两套实现。首页不再使用
  演示时，一并删除演示 crate。

## 5. 浏览器演示

### 5.1 职责

演示 crate 拥有场景、步长、车辆补充、路权选择、位姿提取与哈希。页面拥有时钟、镜头、绘制、
控件与无障碍处理。页面不得推算车辆位置来代替模拟结果；为使画面平滑，可以在两拍已提交的
位姿之间插值。

楼房、车身、树木、路灯等布景由页面绘制，页面须注明它们不属于 LaneFlow。演示中的车都按 4.5 米长模拟，画出的
车身按车型长短不一，页面同样须注明。

接口给出前保险杠中点的位置与该处车道的方向，不含车身的姿态。把整个车身按这个方向摆放，转弯时后轮会横向
滑动。页面按后轮不侧滑的条件，由前保险杠走过的路径推算车身的朝向，并注明这一点。推算只用于绘制，不改变
前保险杠的位置；读数仍是模拟给出的朝向。

### 5.2 接口

接口由 `wasm-bindgen` 生成，crate 遵守工作区的 `unsafe_code = "forbid"`。方法与用法见
[crate 说明][web-demo-readme]，接口须满足：

- 创建时接收车辆数与种子。车辆数超出场景允许范围时返回错误，不静默截断。
- 推进以整拍为单位，步长由 crate 固定并可读取。crate 不读取时钟或随机源。
- 输出为数值数组的副本：车辆编号、位置、朝向、速度与灯色，另有静态车道折线与停止线。页面不
  持有指向模块内存的视图。
- 车辆驶出后补充的新车使用新编号，页面据此不在两辆车之间插值。
- 哈希覆盖页面能读到的全部输出：步长、场景几何，以及每一拍的车辆与灯色。按固定字节顺序计算，
  以 64 位十六进制文本返回。页面可以只显示开头一段，比较时用全文。
- 参数不是整数或超出范围时返回错误，不沿用 JavaScript 传给整数参数时的截断。
- 失败以错误返回。推进失败的实例不再推进，页面不在失败后自动重建循环。

浏览器只使用一个执行线程，因此不需要共享内存，也不需要跨源隔离响应头。GitHub Pages 不能设置这类
响应头，改用多线程须先更换托管平台。

### 5.3 页面行为

- 首页文字、导航与静态画面不依赖 JavaScript 即可阅读；演示在首屏内容显示后加载。
- 滚动首屏时，镜头在三个视角之间连续移动，页面不接管滚动。
- 首屏停留在窗口中，因此控件须始终在窗口内。手机横放等很矮的窗口中，文字在左、画面在右；又窄又矮的窗口中，
  控件排成一行，更矮时不显示说明文字，读屏软件仍会读出。窗口高度不足 300 像素时，向下滚动即可看到控件。
- 演示移出屏幕、标签页隐藏或访客暂停后停止推进。恢复时从停下的位置继续，不补算错过的时间。
  访客手工暂停后，重新可见时不自动播放。哈希核对同样只在图表可见时推进。
- 每帧推进的拍数有上限，设备跟不上时放慢，不连续堆积。
- 设备跟不上时降低绘制的清晰度，不影响模拟；降低后没有变快的，恢复原来的清晰度。
- 访客要求减少动态效果时默认暂停，由访客主动播放；镜头、主题与语言直接切换，没有过渡动画。
- 装载、实例化或推进失败、浏览器不支持 WebGL 2，或显卡中断绘制时，显示静态画面与一句说明，其余内容不受
  影响。首页的脚本本身没有下载到时，与没有脚本时一样排版。
- 明暗主题默认跟随系统。访客手动切换后，选择保存在浏览器的本地存储中，下次打开时在页面显示之前生效；不能
  使用本地存储时只在当前页面有效。
- 演示正在运行时，切换语言不重新载入页面，模拟接着运行：脚本取来另一种语言的页面，换上其中的文字与地址，
  结果与直接打开那个页面相同。演示没有运行、取不到页面或网站已经更新时，按普通链接打开，浏览器支持时带过渡。
  就地切换不增加历史记录，因此后退会离开首页，不会换回原来的语言。
- 演示加载完成、控件出现时，下方内容的位置不变。
- 控件可用键盘操作，并有可读名称。读屏软件播报加载与失败，不播报不断变化的步数。

### 5.4 哈希核对

首页提供“核对”操作：在浏览器中重新推进 6000 拍，与原生程序的结果比较。原生结果由同一提交
在构建时生成，不手工填写。CI 的核对装载实际发布的模块，经同一套生成的接口运行，负载固定为 100 辆车、
6000 拍与种子 0 到 4；原生结果缺少种子或标错负载时检查失败。

这个哈希是 [ADR 0033][adr-0033] 的内部完整性摘要：只由演示 crate 产生和重算，使用带域分隔前缀与
版本的 BLAKE3-256。它随每次构建重新生成，只在同一提交的两种产物之间比较，不作为跨版本的基线，
也不是制品身份。

页面只能说明“这个场景在这个浏览器里得到了与原生程序相同的结果”。[ADR 0003][adr-0003] 与
[ADR 0028][adr-0028] 不承诺跨处理器、跨机器的位级一致，首页不得把核对结果写成平台承诺。
核对不一致时如实显示不一致，并给出种子与两个哈希。

### 5.5 体积预算

`.wasm` 与生成的接口文件合计，按 gzip 9 级压缩后不超过 1,000,000 字节，超出时检查失败。
选用 gzip 是因为 GitHub Pages 用它传输 `.wasm`，实测的传输体积比 9 级大不到 1%。演示按体积
优先编译，配置在根 `Cargo.toml` 的 `web-demo` profile 中。

首页的静态画面与分享图每张不超过 300 KB。第二批画廊的录屏每段不超过 4 MB，点击后才下载。

## 6. 内容来源

### 6.1 事实只写一处

| 内容                       | 来源                                           | 网站怎样使用                     |
| -------------------------- | ---------------------------------------------- | -------------------------------- |
| 文档标题、状态、摘要、正文 | `docs/` 经 `export-docs` 输出的 `catalog.json` | 按稳定文档 ID 选取，不改写       |
| 术语                       | 同一目录中的 `terminology`                     | 直接展示，英文别名不当作英文定义 |
| 当前能力与限制             | [当前能力与限制][capabilities]                 | 首页引用并链接，不另写一份       |
| 公开 crate、平台与 feature | #1327、#1329 接受后的长期文档                  | Rustdoc 的包集合由它决定         |
| 工具链版本                 | `rust-toolchain.toml`                          | 构建时读取                       |
| 品牌标记                   | `assets/brand/`                                | 直接引用，遵守其使用规则         |

首页与上手页的文案、导航与画廊说明是网站自有内容，写在 `site/`。涉及能力、限制或性能的句子必须能链接
到上表中的来源。没有认证的性能数字不出现在网站上。

页面给出的命令、操作方法与接入步骤须实际做过一遍才能合入：命令在全新克隆中执行，接入步骤在仓库之外的
项目中照做，并核对画面或输出与文字一致。

### 6.2 双语与路由

- 英文在 `/`，中文在 `/zh/`，页面语言标记分别为 `en` 与 `zh-CN`。
- 首发双语集合：第一批是首页与上手，第二批是架构与宿主职责、能力与限制、示例画廊。
- 正式文档以中文为准。只有中文的文档只出现在 `/zh/`，英文导航中的链接标明 “Chinese only”。
  不为它们生成英文占位页。
- 译文记录来源文档 ID 与来源 `revised_date`。来源缺少该字段时，先补齐再登记译文。来源日期更新后，
  译文页显示“译文可能落后”的提示，直到复核。
- 首页与上手页的两种语言在同一个 PR 中修改。每种语言按母语读者的习惯单独写，不逐句对照翻译，句子的拆分
  与列表的项数可以不同。
- 文案要自然、简练，只做到语法正确不够。审阅者把两种语言各自通读一遍，并确认两边的事实与
  限制一致。
- 全站只有一个 404 页面，放在根目录，同时写中英文，并分别链接到两个首页。
- 正式文档的路径为 `/zh/docs/{id}/`，Rustdoc 位于 `/api/`。部署子路径由适配器统一加上。

### 6.3 渲染与链接

适配器使用目录中的锚点映射，不自行计算标题锚点。Starlight 会为重复标题自动编号，两者不一致
时以目录为准，构建失败并列出差异。

链接分为三类：指向已发布页面的转为站内链接；指向未发布文档或源码的转为固定提交的 GitHub
链接；外部链接保持不变。解析不到目标时构建失败。

首页与上手页中的仓库链接是例外，指向 `main`：它们供访客阅读当前的文档，不作为所发布版本的依据。

正式文档中的脚本不执行。提示块、表格、代码、Mermaid 与图片由站点渲染；遇到不支持的写法时
构建失败，不静默丢弃。

### 6.4 API 文档

`/api/` 由 Rustdoc 生成。包、目标平台与 feature 逐项取自 #1327、#1329 接受后的长期文档，不使用
`--workspace` 或 `--all-features` 代替。每次从空目录生成，并核对最终的包页面集合与该清单一致。

首次 Alpha 前如需发布 API 文档，页面须标明它来自源码提交，不是 Alpha 的支持承诺。

### 6.5 搜索

站点页面使用 Pagefind，按语言分别建立索引，中文支持分词。API 使用 Rustdoc 自带的搜索。
两处搜索不合并，页面注明各自范围。

第一批只有首页与上手页，不生成搜索索引。

## 7. 依赖与安全

### 7.1 依赖

许可证、安装、锁定与漏洞规则以[依赖安全基线][dependency-security]第 9 节为准，CodeQL 的语言与运行
时机以[安全扫描基线][security-scanning]第 2.1 节为准。下面是试验中发现、合入前必须处理的内容。

**第一批。** 7 条 npm 告警（其中 2 条 `high`）都来自处理 SVG 的 `svgo` 所依赖的 `css-select` 与
`css-what`，`svgo` 没有包含修复的版本。`site/package.json` 用 `overrides` 把这两个包指定为已修复的版本，
告警因此全部消除，没有登记例外。`svgo` 改为依赖已修复的版本后删除该设置。

**首页街景。** three.js 声明为 MIT，发布的文件中另有几段取自他处的代码不在允许列表内。首页没有用到它们，
构建时删去，逐项核对的记录在 `xtask/data/site.toml` 中。两款字体采用 OFL-1.1，按依赖安全基线第 9.1 节
只允许用于登记过的字体。车辆模型由维护者制作，随本仓库的许可证发布。

**第二批。** 两处随网站分发的内容不在允许列表内：

- Pagefind 1.6.0 的 WebAssembly 内嵌 `minicbor`，许可证为 BlueOak-1.0.0；
- Rustdoc 的输出自带 OFL-1.1 字体与 CC-BY 的 Rust 图标。

第二批合入前须由维护者逐项裁定，或改为不分发这些内容。裁定前检查按不允许处理。首页不包含它们。

构建链目前有两类弱 copyleft 包：Vite 使用的 `lightningcss`（MPL-2.0），以及 Astro 可选的图片处理库
`sharp` 所带的 `libvips`（LGPL-3.0-or-later）。站点关闭 Astro 的图片处理，`sharp` 随锁文件安装，但不
使用。两者按设计不随网站分发，由依赖安全基线第 9.1 节的来源核对确认。

站点关闭 Astro 的使用统计上报。

### 7.2 网页自身

脚本、字体、图片与模型都由本站提供，页面不向第三方请求任何内容，也没有统计代码、Cookie、登录与表单。浏览器
本地存储只保存访客选择的主题。

GitHub Pages 不能设置响应头，内容安全策略写在每个页面 `<head>` 开头的 `<meta>` 中，位于所有脚本
之前。脚本只允许同源文件，另为 WebAssembly 放行 `wasm-unsafe-eval`。首页、上手页与 404 页面没有内联脚本
和样式，读取主题的脚本是单独的文件。策略是固定的一份，检查也不允许出现内联内容。第二批的 Starlight 页面带有
内联脚本，届时由构建后的步骤计算它们的 SHA-256 并逐条放行，不对脚本使用 `unsafe-inline`。Astro 自带的策略
功能没有覆盖 Starlight 的全部内联脚本，因此不采用。

`<meta>` 不支持 `frame-ancestors`，无法阻止其他网站嵌入页面。站点没有登录和敏感操作，接受这一限制。

GitHub Pages 让所有文件缓存 10 分钟，不能修改。资源文件名带内容哈希，避免新旧版本混用。发布后
10 分钟内，访客可能拿着旧页面请求已经删除的演示文件，此时按第 5.3 节显示静态图。

## 8. 检查接线

### 8.1 任务

| 任务              | 内容                                                                                                                                                                                                                                                                                                                                                   | 何时执行                                          |
| ----------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------- |
| `Web demo checks` | 编译 `wasm32-unknown-unknown`、在浏览器中装载发布的模块并对比 5 个种子的哈希、核对体积                                                                                                                                                                                                                                                                 | 受影响包包含 `laneflow-web-demo`，或检查自身变化  |
| `Site checks`     | 安装依赖、漏洞审计、类型检查、构建、核对最终制品的文件来源与许可证、核对字体的登记并找出子集缺少的字、生成第三方声明、检查站内链接与锚点、核对图片与整站大小、确认 404 页面与每页的安全策略、在浏览器中打开两种语言的首页与上手页，核对哈希、演示只在可见时推进、复制按钮可用、每页都可以切换语言且演示不中断、主题可以切换且会被记住。PR 上传构建结果 | 下表中的站点输入变化，或 `Web demo checks` 会执行 |

两项任务不新增 required check 名称。它们与 `Format derived check` 一样是独立 job，结果由必查的
`Rust checks` 核对：应执行而未成功时 `Rust checks` 失败，不适用时以显式 skip 成功并记录原因。

### 8.2 影响输入

演示 crate 是工作区成员，[影响计划][ci-plan]沿 Cargo 依赖图自动得出它的受影响情况。站点的
输入在同一份注册表中登记：

- 第一批：`site/**`、`assets/brand/**`、核对命令及其登记文件、`laneflow-web-demo` 的受影响结果、
  `rust-toolchain.toml` 与站点工作流；
- 第二批：再加 `docs/**`、`xtask` 的导出代码、`crates/**/examples/`、`examples/**` 与公开 crate。

只修改 `site/**` 时执行 `Site checks`，对 Rust 测试登记为不适用，理由是没有 Rust 代码读取
该目录。未登记的路径仍按未知处理，扩大到全量。计划计算失败时，已接入的任务都执行。

`merge_group` 与 `main` 上没有计划，由 `ci.yml` 的路径过滤器按同一份输入判定，两者一致由 `xtask` 的测试核对。
检查没有发布权限。

只改文档时不执行 `Site checks`，因此网站链接到的仓库文件是否存在，由始终执行的 `check-docs` 核对。

站内链接与锚点校验不访问外部网址。安装 npm 依赖与漏洞审计只访问 npm 官方 registry；审计服务不可用时
检查失败，不记为没有告警。

### 8.3 接入顺序

规则生效时，执行它的检查必须已经存在：

- #1873 只接入 `Web demo checks`。
- 第一个引入 `site/` 的 PR 属于 #1575 第一批，须同时交付：`Site checks` 及其注册表条目、`Rust checks`
  对它的核对、`/site` 的 Dependabot 配置、`javascript-typescript` 分析，以及仍需保留的告警例外。缺少
  任何一项都不合入。
- #1579 在 `site/` 中的部分须在此之后合入，`docs/` 与 `xtask` 中的部分不受此限。
- 发布工作流与域名可以后置，由 #1580 与 #1581 交付。

## 9. 发布

### 9.1 渠道

| 渠道    | 来源                             | 触发                   | 查看方式                      |
| ------- | -------------------------------- | ---------------------- | ----------------------------- |
| PR 产物 | PR 的合并快照                    | `Site checks` 通过后   | 下载 Actions 产物，在本地打开 |
| 生产    | 维护者指定、已合入 `main` 的提交 | 手动触发，并经环境审批 | `https://laneflow.dev`        |

- GitHub Pages 每个仓库只有一个站点，不提供在线的 PR 预览或开发预览。PR 产物保留 7 天，须经本地
  静态服务器打开，命令见[站点说明][site-readme]。
- 普通 `main` 更新不改变生产站。
- 首次 Alpha 前，生产站标明“尚未发布，仅支持从源码接入”。
- 每次发布的身份、先后顺序与回退见第 9.5 与 9.6 节。

### 9.2 构建与发布分离

发布工作流只能从 `main` 手动触发，依次执行以下 job：

| job  | 写权限                | 内容                                                                 |
| ---- | --------------------- | -------------------------------------------------------------------- |
| 计划 | 无                    | 从 `main` 编译 `xtask`，读取发布记录，确定要发布的身份与基线         |
| 构建 | 无                    | 检出要发布的提交，产出并核对静态目录，计算摘要，上传为本次运行的产物 |
| 审批 | 无                    | 等待维护者在 `site-release` 环境中批准。批准前可以下载产物检查       |
| 开始 | `deployments`         | 重新读取发布记录，符合第 9.6 节的条件时写入“部署中”                  |
| 部署 | `pages` 与 `id-token` | 核对记录、摘要与身份，把同一次运行的产物交给 GitHub Pages            |
| 结果 | `deployments`         | 写入成功或失败                                                       |

- 核对一律使用计划 job 编译的 `xtask` 与它内含的许可证范围。发布较早的提交时，构建工具与依赖版本取自该
  提交，核对规则仍是现行的。
- 构建 job 也使用该提交中的 action，因此能够发布的最早提交是加入发布工作流的那一个。计划 job 在构建之前
  核对，更早的提交当即拒绝。
- 部署 job 只读查询发布记录，不检出代码，不安装依赖，不重新构建。写记录的两个 job 不接触产物。
- 发布工作流以 `cache-mode: none` 禁止读写 Actions 缓存：构建 job 执行指定提交的代码，而工作流运行在
  `main` 上，否则这些代码能写入 `main` 的缓存。
- 审批与部署使用两个环境。`site-release` 设置审批人，`github-pages` 只供部署 job 使用，两者都只允许
  `main`。如果审批放在部署 job 上，“部署中”就会先于审批写入，等待期间其他请求也都会被挡住。开始 job
  核对本次运行确有审批，环境没有设置审批人时拒绝。

发布使用 GitHub 为每次运行签发的临时凭据，仓库不保存任何部署令牌。PR 与 `merge_group` 的检查没有
上述写权限。不使用 `pull_request_target`。

### 9.3 平台比较

下表比较各平台的免费套餐。

| 项目                   | GitHub Pages            | Cloudflare Pages             | Cloudflare Workers         |
| ---------------------- | ----------------------- | ---------------------------- | -------------------------- |
| 部署凭据               | 沿用 GitHub，不保存令牌 | 另管一个部署令牌             | 另管一个部署令牌           |
| 使用不带 `www` 的域名  | 四条 A 与四条 AAAA 记录 | 域名须由 Cloudflare 解析     | 域名须由 Cloudflare 解析   |
| 在线 PR 预览           | 不提供                  | 支持                         | 支持                       |
| 自定义响应头           | 不支持                  | 支持                         | 支持                       |
| 站点大小               | 整站不超过 1 GB         | 20,000 个文件，单个 25 MiB   | 20,000 个文件，单个 25 MiB |
| 流量                   | 每月 100 GB 软限制      | 静态请求免费                 | 静态请求免费               |
| 按范围请求返回部分内容 | 支持                    | 不支持，返回完整文件         | 不支持，返回完整文件       |
| 官方方向               | 不适用                  | 继续可用，新功能投向 Workers | 建议新项目使用             |

首版是一个静态首页，不必为部署另管令牌，因此选 GitHub Pages。放弃的是在线预览与响应头。

GitHub Pages 能按范围返回内容，第二批画廊的录屏可以在 Safari 中按需播放，上线前仍须实测。

按演示约 0.83 MB 粗算，每月 100 GB 可供约十万次首次访问。

### 9.4 域名与更换平台

`laneflow.dev` 在 GoDaddy 注册，有效期到 2029 年 12 月，由 Cloudflare 解析，以后改用它的托管时不必再
迁移域名。启用域名按以下顺序进行，避免域名被他人占用：

1. 在 GitHub 组织中验证 `laneflow.dev`，验证结果同时覆盖它的直接子域名；
2. 在仓库的 Pages 设置中填写 `laneflow.dev`；
3. 在 Cloudflare 删除从 GoDaddy 带来的停放记录，按 [GitHub 的说明][github-pages-domain]添加四条 A
   记录与四条 AAAA 记录，并把 `www` 的 CNAME 指向 `illusion-tech.github.io`，由 GitHub 跳转到
   `laneflow.dev`；
4. 证书签发后启用强制 HTTPS。

这些记录都设为“仅 DNS”，不经过 Cloudflare 代理，由 GitHub 直接签发和续期证书。所有 `.dev` 域名都
[只能通过 HTTPS 访问][dev-https]，证书签发前网站无法打开。

不使用通配解析。停用网站时先删除上述解析记录，再移除 Pages 设置。

产物是纯静态目录，不含平台专用内容，更换平台只需改发布 job 与域名解析。出现以下情况时
重新评估平台：

- 审阅经常需要在线预览；
- 月流量持续接近 100 GB；
- 演示需要多线程，或安全要求必须使用响应头；
- 从中国大陆实测无法稳定访问，而主要访客在大陆。改用大陆的服务器需要 ICP 备案，而 `.dev` 不在
  [可备案的域名后缀][icp-suffixes]之列，届时须另用域名。

### 9.5 发布身份

每次发布有一份完整身份，由三部分组成：

| 部分           | 内容                                                                                                |
| -------------- | --------------------------------------------------------------------------------------------------- |
| 首页           | 源码提交。首页、演示与站点界面都取自它                                                              |
| 文档与 `/api/` | 同一个已发布版本号及其精确源码提交。首次 Alpha 前没有版本号，只记源码提交；第一批没有文档，此项为空 |
| 制品           | 完整静态目录的 SHA-256：按路径排序列出每个文件及其 SHA-256，再对这份清单取摘要                      |

- 首次 Alpha 前，上手页讲的是从 `main` 的源码接入，内容取自首页身份的提交；之后归入文档身份。
- 首页提交与文档版本是两个独立输入。没有指定文档版本时，沿用当前已部署的文档身份，因此更新首页只改变
  首页身份与制品摘要。更换文档版本必须显式指定。
- 除上述的上手页外，文档页的内容，不论写在 `docs/` 还是 `site/`，都取自文档身份的提交；术语、安装说明与
  Rustdoc 也是。
  站点界面不支持该提交的目录 `schema_version` 时，构建失败。
- 两个提交都须已合入 `main`。有版本号时，还须核对该版本已经发布，且提交与它的发布 tag 一致。
- 首页与文档的身份写入站点根目录的 `identity.json`，并显示在页脚。制品摘要写入发布记录，不写入制品自身。
- 每次部署新增一条发布记录，编号唯一且递增，回退也不例外。记录保存完整身份、请求类型、审批与部署结果，
  须长期可查，不依赖会过期的 Actions 日志与产物。

发布记录存放在 GitHub Deployments 的 `site-release` 环境中：身份等内容写在部署的 `payload` 里，结果是它的
状态。写入它只需要 `deployments` 权限，不能改动代码；存在 Git 分支或 Release 中则需要 `contents` 写权限。
编号写在 `payload` 中，不使用 GitHub 的部署 ID。有写权限的维护者能够改动或删除这些记录，网站的发布本来就由
他们负责，接受这一限制。

### 9.6 发布顺序与回退

从重新读取记录到写入结果的三个 job 属于同一个并发组，串行执行，审批不在其中。串行只保证不同时部署，先后由
下面的核对决定，普通发布与回退都适用：

1. 构建开始时，把最近一条成功的发布记录的编号与完整身份记为本次请求的基线，并记下在它之后被放弃的记录
   （见第 5 条）。基线不取自可能被缓存的网页。首次发布的基线为空。
2. 审批通过后、部署之前，重新读取发布记录。最近一条成功记录或被放弃的记录与构建时不同，或读取失败时，拒绝
   部署，须重新发起请求。
3. 产物摘要与本次请求的完整身份不同时，拒绝部署。
4. 部署前写入状态为“部署中”的记录，结束后改为成功或失败。部署 job 第一次运行时，在交给 GitHub Pages 之前
   拒绝，记为失败；此后出错、超时或中断，或重新运行时没有成功，都不能确定线上内容，记录保留“部署中”。
5. 已有记录停在“部署中”时，拒绝所有请求，直到重新运行它的部署 job，把同一份制品再部署一次并取得成功。
   不根据线上内容推断上一次是否生效：首次发布、新旧身份相同，或网站暂时读不到时，线上内容不足以判断。
   无法再部署时，由维护者放弃这条记录，并立即重新发布或回退。放弃与失败不同：线上可能已经是它的内容。
6. 失败后须重新发起请求。重新运行仍使用发起时的 `main` 与其中的核对规则，GitHub 也会沿用以前的审批，因此
   部署之前的各个 job 都只接受第一次运行。部署与结果两个 job 可以重新运行，但只在本次运行写入的记录仍是
   “部署中”时有效：这时其他请求都被拒绝，部署的仍是审批过的制品。

比较编号而不只比较身份，是因为回退会让同一个身份再次成为当前身份。因此，等待审批期间已有新发布的运行，
以及重新运行的旧发布 job，都不能覆盖当前站点。

**普通发布**还要求当前已部署的首页提交与新的首页提交相同，或是它的祖先；文档版本不低于当前版本。首次
Alpha 前，文档提交按同样的祖先关系判断。在基线之后被放弃的记录，也按同样的要求核对。

**回退**是一次独立的请求，不是重新运行旧 job。请求须指定目标发布记录并写明原因，重新经过审批，可以回到
较早的身份。产物来源有两种：

- 旧产物仍在保留期内：从原运行取回，摘要须与目标记录一致，再上传为本次运行的产物。发布产物保留 30 天。
- 旧产物已过期：按目标记录的两个提交重新构建，记录新的摘要。

两种来源都要通过现行的发布前检查，包括完整身份、文件来源与许可证、漏洞、站内链接、安全策略和整站大小，
不能沿用旧运行的通过结果。首页增加功能后，检查也增加相应的核对，而较早发布的首页没有这些功能。检查按提交
登记已经发布、仍需要能够回退到的旧首页，只对它们省去这些核对；其他提交缺少其中任何一项功能时失败。

[#1580][issue-1580] 须实测以下情形：

- 两次普通发布倒序审批，较旧的被拒绝；
- 重新运行旧的运行或其中的发布 job 被拒绝，包括 `main` 已有新提交、发布记录没有变化，以及回退后当前身份与
  它的基线身份相同的情形；
- 产物摘要不符，或已有记录停在“部署中”时被拒绝；
- 放弃一次部署后，之前等待审批的请求被拒绝，新的请求可以发布；
- 部署中断后重新运行部署 job，记录改为成功；GitHub Pages 仍在处理上一次部署时，重新运行失败，记录不变；
- 从同一个 `main` 提交连续发起两次发布，GitHub Pages 用同一个编号标识它们，两次的结果都与线上内容相符；
- 只更新首页时，文档身份不变；
- 两种来源的回退都成功，并各自新增一条记录。

## 10. 任务分工

| 任务  | 交付                                                                                                               | 开始条件                                                  |
| ----- | ------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------- |
| #1873 | 演示 crate、`Web demo checks`                                                                                      | 本设计接受                                                |
| #1575 | 第一批：双语首页接入演示，按第 8.3 节接入 `Site checks` 与扫描，以及双语上手页；第二批：架构、能力与限制、示例画廊 | 第一批需要 #1873 的接口                                   |
| #1579 | 文档目录适配、译文关联、锚点与链接校验                                                                             | 本设计接受；`site/` 中的部分在第一批引入 `site/` 之后合入 |
| #1580 | 第一批：发布、身份与回退；第二批：Rustdoc 与 `/api/`                                                               | 第一批需要 #1575 的第一批；第二批需要 #1579 与 #1329      |
| #1581 | 前半段：首页上线验收；后半段：首次 Alpha 切换                                                                      | 后半段需要实际发布的包                                    |

首页上线不依赖 #1327、#1329 与 #1331，它只介绍现有的[源码接入方式][source-integration]。网站不是
crates 发布的前置条件。

域名验证、DNS、Pages 设置与第 9.2 节的两个环境由维护者在 #1580 与 #1581 中配置。

## 11. 可行性依据

2026-12-25 在仓库外完成了一次搭建，使用 Astro 7.5.3、Starlight 0.43.4 与 `wasm-bindgen` 0.2.131，
演示基于 `main@1a467575`，走廊场景 100 辆车。

| 检查               | 结果                                                                                                      |
| ------------------ | --------------------------------------------------------------------------------------------------------- |
| 双语站点构建       | Node 22、24、26 均通过，8 个页面约 2 秒，未执行任何依赖安装脚本                                           |
| 首页装载演示       | 中英文首页在 Chromium 中都能实例化演示，没有页面错误                                                      |
| 中文搜索           | “信号灯”“固定步推进”“车道图”都能找到对应中文页                                                            |
| 子路径构建         | 以 `/laneflow/` 构建成功，链接带有该前缀                                                                  |
| 内容安全策略       | 策略写在 `<meta>` 中，每页最多放行 9 段内联脚本；首页演示、文档页与中文搜索都没有报错，未放行的脚本被拦截 |
| 404                | 用本地服务器模拟全站共用根目录 404 页面，中文未知路径得到英文页面，因此第 6.2 节要求双语                  |
| GitHub Pages 传输  | 在一个公开的 GitHub Pages 站点上实测：`.wasm` 类型正确，用 gzip 压缩，支持按范围请求，缓存 10 分钟        |
| 哈希一致           | 种子 0 到 4 各 6000 拍，速度优先与体积优先两种产物在 Chromium 中都与 x86-64 Linux 原生程序相同            |
| 演示体积，速度优先 | 原始 3,056,488 字节，gzip 9 级 986,360 字节，Brotli 11 级 714,399 字节                                    |
| 演示体积，体积优先 | 原始 2,625,874 字节，gzip 9 级 831,515 字节，Brotli 11 级 614,925 字节                                    |
| npm 许可证         | 直接用于网页的框架为 MIT；构建链含 MPL-2.0 与 LGPL-3.0-or-later                                           |
| npm 漏洞告警       | 7 条，其中 2 条 `high`，都来自处理 SVG 的 `svgo`；当前没有可用的兼容升级                                  |

速度优先的产物距离体积上限只有约 1%，因此演示按体积优先编译。两种产物每拍都在
0.2 毫秒以内，这是云端机器上的探索观察，不是性能结论。

尚未验证：Firefox、Safari、真实手机与 ARM 处理器，实际部署到 GitHub Pages，Rustdoc 合并后的整站
大小，`catalog.json` 的完整适配，以及从中国大陆访问的可用性与速度。

平台事实的来源：[GitHub Pages 限额][github-pages-limits]、[自定义工作流][github-pages-workflows]、
[自定义域名][github-pages-domain]、[域名验证][github-pages-verify]、[重新运行工作流][github-rerun]、
[`frame-ancestors`][mdn-frame-ancestors]、[Cloudflare Pages 限额][pages-limits]、
[Pages 响应行为][pages-serving]、[Pages 自定义域名][pages-custom-domains]、
[Workers 自定义域名][workers-custom-domains]、[Workers 最佳实践][workers-best-practices]、
[Workers 静态资源计费][workers-assets-billing]、[Pages 迁移对照][pages-migration]与
[Pagefind 多语言搜索][pagefind-multilingual]，均于 2026-12-25 查阅。

[issue-1327]: https://github.com/illusion-tech/laneflow/issues/1327
[issue-1329]: https://github.com/illusion-tech/laneflow/issues/1329
[issue-1574]: https://github.com/illusion-tech/laneflow/issues/1574
[issue-1575]: https://github.com/illusion-tech/laneflow/issues/1575
[issue-1579]: https://github.com/illusion-tech/laneflow/issues/1579
[issue-1580]: https://github.com/illusion-tech/laneflow/issues/1580
[issue-1581]: https://github.com/illusion-tech/laneflow/issues/1581
[issue-1582]: https://github.com/illusion-tech/laneflow/issues/1582
[issue-1873]: https://github.com/illusion-tech/laneflow/issues/1873
[adr-0003]: ../adr/0003-runtime-tick-and-determinism.md
[adr-0028]: ../adr/0028-integer-millimeter-traffic-geometry.md
[adr-0033]: ../adr/0033-digest-role-and-algorithm-selection-authority.md
[capabilities]: ../reference/capabilities.md
[ci-plan]: ci-affected-verification-plan.md
[code-language-policy]: ../governance/code-language-policy.md
[dependency-security]: ../governance/dependency-security.md
[security-scanning]: ../governance/security-scanning.md
[source-integration]: ../guides/source-integration.md
[site-readme]: ../../site/README.md
[release-guide]: ../guides/website-release.md
[web-demo-readme]: ../../tools/laneflow-web-demo/README.md
[workers-best-practices]: https://developers.cloudflare.com/workers/best-practices/workers-best-practices/
[workers-assets-billing]: https://developers.cloudflare.com/workers/static-assets/billing-and-limitations/
[pages-migration]: https://developers.cloudflare.com/workers/static-assets/migration-guides/migrate-from-pages/
[pages-limits]: https://developers.cloudflare.com/pages/platform/limits/
[pages-serving]: https://developers.cloudflare.com/pages/configuration/serving-pages/
[workers-custom-domains]: https://developers.cloudflare.com/workers/configuration/routing/custom-domains/
[pages-custom-domains]: https://developers.cloudflare.com/pages/configuration/custom-domains/
[github-pages-limits]: https://docs.github.com/en/pages/getting-started-with-github-pages/github-pages-limits
[pagefind-multilingual]: https://pagefind.app/docs/multilingual
[github-pages-workflows]: https://docs.github.com/en/pages/getting-started-with-github-pages/using-custom-workflows-with-github-pages
[github-pages-domain]: https://docs.github.com/en/pages/configuring-a-custom-domain-for-your-github-pages-site/managing-a-custom-domain-for-your-github-pages-site
[github-pages-verify]: https://docs.github.com/en/pages/configuring-a-custom-domain-for-your-github-pages-site/verifying-your-custom-domain-for-github-pages
[dev-https]: https://www.registry.google/domains/dev/
[icp-suffixes]: https://help.aliyun.com/zh/icp-filing/basic-icp-service/user-guide/prepare-and-check-the-domain-name
[github-rerun]: https://docs.github.com/en/actions/how-tos/manage-workflow-runs/re-run-workflows-and-jobs
[mdn-frame-ancestors]: https://developer.mozilla.org/en-US/docs/Web/HTTP/Reference/Headers/Content-Security-Policy/frame-ancestors
