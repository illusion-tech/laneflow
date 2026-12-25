# 官网

LaneFlow 官网的源码，使用 Astro 与 Starlight，输出纯静态文件。目前有双语的首页与上手页，以及
404 页面。设计、语言边界与发布方式见[对外网站设计][website]，npm 依赖的规则见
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

| 路径              | 内容                                                               |
| ----------------- | ------------------------------------------------------------------ |
| `src/home/`       | 首页模板与文案；两种语言写在同一个 `copy.ts` 中，须同时修改        |
| `src/pages/`      | 网址入口；上手页的两种语言各写在自己的文件中，须同时修改           |
| `src/layouts/`    | 各页共用的页首、页尾与命令块                                       |
| `src/commands.ts` | 页面给出的命令                                                     |
| `src/demo/`       | 演示：时钟、镜头、绘制、控件与哈希核对；交通状态全部来自演示 crate |
| `src/assets/`     | 演示不可用时显示的静态图                                           |
| `build/`          | 构建时记录每个输出文件的来源，并删除没有页面用到的文件             |

- 页面用到的素材与脚本须经构建工具引用。放进 `public/` 的文件没有来源记录，核对会失败。
- 网站链接到的仓库文件登记在 `src/documents.json` 中。移动这些文件时须同时更新，`check-docs` 会核对。
- 修改命令、操作方法或接入步骤后，按[对外网站设计][website]第 6.1 节实际做一遍。
- 从 npm 包引入会打包进页面的代码时，在 `xtask/data/site.toml` 中登记核对记录。
- 品牌标记直接引用 `assets/brand/`，不复制。

## 更新静态图

静态图是首页自己绘制的画面。修改场景的绘制后须重新截取，否则演示加载完成时画面会跳变。

1. 构建并预览网站，在 Chrome 开发者工具的 Rendering 面板中，把 `prefers-reduced-motion` 设为 `reduce`。
   页面会停在与静态图相同的第 1600 步。
2. 分别在浅色与深色下，对首屏的 `<canvas>` 节点截图。宽屏图的窗口为 1920×1030，设备像素比为 1；窄屏图的
   窗口为 480×900，设备像素比为 2。
3. 转为 WebP，替换 `src/assets/` 中的同名文件。每张不得超过 300 KB。

[website]: ../docs/design/website.md
[dependency-security]: ../docs/governance/dependency-security.md
[web-demo]: ../tools/laneflow-web-demo/README.md
[release]: ../docs/guides/website-release.md
