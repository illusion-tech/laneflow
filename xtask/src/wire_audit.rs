//! Wire / toolchain 审计边界（#376）。
//!
//! 不变量：workspace 内仅钉版 flatc 生成物、登记的 mmap、ADR 0031 数值与
//! os-probe（docs/design/os-probe.md）crate 可含 unsafe，且该边界不能被配置 /
//! 环境注入削弱。机制：
//!
//! 1. Cargo.lock resolved 钉版唯一性（有界文本检查）：flatbuffers（wire 生成物
//!    运行时）与 memmap2/tempfile（mmap 例外 crate 的全部依赖）逐一断言
//!    version/source/checksum，`[patch.crates-io]` 换名替换或 registry 漂移
//!    均被拒绝。
//! 2. 两个 wire crate 只承载钉版生成物，全部在 required check（本审计）内闭合：
//!    manifest 卫生（真 TOML 解析两个已知 manifest——[package] 必须存在、不得
//!    声明 build 脚本键、auto* 四键必须显式关闭以禁绝 Cargo 自动 target 发现、
//!    [lib] 固定指向 src/lib.rs 包装器、不得声明 bin/test/bench/example
//!    target 段与 [target] 条件依赖段、[dependencies] 恰好一条
//!    `flatbuffers = { version = "=<钉版>", default-features = false,
//!    features = ["std"] }` 且无 dev/build 依赖段、package 根目录不得存在
//!    build.rs 与 src/bin/、tests/、benches/、examples/ 目录）；包装器 lib.rs
//!    与 `xtask/src/wire_pins/` 下钉版副本字节相等。两个包中除指定生成物外的
//!    每个 `.rs` 均由与 Schema Codegen 共用的手写源码检查覆盖，包括未接入模块树的文件。
//!    生成 .rs 的 sha256 与钉版常量一致（字节正确性在本审计闭合；
//!    schema+flatc → bytes 的语义对应另由 schema-codegen.yml 的
//!    clean-regeneration 证明）。这些钉版叠加后，wire crate 内不存在任何
//!    可写入手写 unsafe 的载体。
//! 3. workspace 成员 lint 分类断言（真 TOML 解析每个成员 manifest）：继承
//!    workspace `unsafe_code = "forbid"` 的成员构成 forbid 集；
//!    `[lints.rust] unsafe_code = "allow"` 只允许两个 wire crate、手写
//!    laneflow-format-mmap、laneflow-motion-kernel 与 laneflow-os-probe。allow
//!    集逐一与登记名单比对，新增例外或
//!    改类一律 fail closed；`deny` 不再是可登记形态（中间档既允许文件级
//!    allow 覆盖、又制造模糊地带，已随 mmap 例外独立成 crate 删除）。
//! 4. forbid 成员的每个 target（lib/bin/test/bench/example）以 hermetic
//!    编译验证：剔除注入向量的环境（RUSTFLAGS / CARGO_ENCODED_RUSTFLAGS /
//!    CARGO_BUILD_RUSTFLAGS / CARGO_TARGET_*_RUSTFLAGS / RUSTC / *_WRAPPER /
//!    CARGO_BUILD_RUSTC* / RUSTC_BOOTSTRAP）、仓库外临时 cwd（仓库内
//!    .cargo/config.toml 因 cargo 配置按 cwd 向上发现而不可达）、默认特性集
//!    与 `--all-features` 全特性集各跑一遍（`cfg(feature)` /
//!    `cfg(not(feature))` 互补分支都必须进入编译单元）、尾参
//!    `-F unsafe_code`。cargo 尾参（`--` 之后）优先级高于 manifest [lints]、
//!    env rustflags 与 .cargo/config.toml rustflags（金丝雀逐次复核，见下），
//!    因此一切文本形态绕过（转义、拆分数组、宏元变量、shell 构造、
//!    include / #[path] / cfg_attr 形态）对本检查无效：无论源码以何形态
//!    进入编译单元，都在同一 crate 编译中过 lint。
//! 5. 尾参优先级语义不依赖文档假设：正式检查前先跑三个金丝雀 crate
//!    （manifest [lints] 注入 / RUSTFLAGS 环境注入 / cwd .cargo/config.toml
//!    注入），三者都必须被尾参击败（编译失败且 stderr 指向 unsafe）；任一
//!    金丝雀编译成功或以非 unsafe 原因失败，即判定工具链行为改变，fail closed。
//! 6. forbid 集文本边界（与第 4 条叠加，二者职责不重叠）：成员 package 目录下
//!    全部 .rs 经 `schema_codegen::strip_non_code` 剥掉注释与字面量后，
//!    `unsafe` token 必须为 0 且不得出现 `allow(unsafe_code)`。文本与 cfg 无关，
//!    因此 feature 组合、`cfg(not(debug_assertions))`、`cfg(windows)` 等非活动
//!    分支里的 unsafe 无处可藏（编译扫描只覆盖活动分支，本扫描补齐）；宏展开
//!    unsafe 的 workspace 内定义体也必含 token（外部依赖宏归残余信任边界）。
//!    forbid 成员禁止 build 脚本（build.rs 可向 OUT_DIR 生成文本扫描不可见的
//!    Rust 源码；metadata custom-build target 与 package 根 build.rs 文件双
//!    通道断言），每个 target 的 src_path 必须是 .rs 扩展名（`[lib] path =
//!    "src/lib.txt"` 形态的非 .rs 源逃逸本扫描，fail closed）且词法归一化后
//!    落在 package 目录内（`[lib] path = "../../payload.rs"` 形态让 cargo
//!    编译包外文件，逃逸本扫描的 package 目录树覆盖面，fail closed），且
//!    源码加载指令同受限：裸 `include` 标识符全面禁绝——宏展开无法拼出新
//!    标识符，故直接调用与元变量碎片拼装形态（宏体 `include $b ($p)`、
//!    调用点 `load!(include, !, ...)` 传参）都必然在源码中留下该标识符；
//!    `include_str!`/`include_bytes!` 是不同标识符，不受影响。path 属性
//!    （含 cfg_attr 包裹形态）目标必须是以 .rs 结尾的包内相对路径。裸
//!    `global_asm` 标识符同禁：`global_asm!` 不要求 unsafe 块，活动分支由
//!    hermetic `-F unsafe_code` 编译拒绝，非活动 cfg 分支不进当前编译
//!    单元，只能由本文本层拒绝；直接调用、限定路径、别名导入与本地回调
//!    传参都在源码中留下该标识符。正常宏回调（`$m!` 转写）不受限——危险
//!    标识符按名检查，不再禁调用名间接化本身。forbid 成员（及根
//!    manifest `[workspace.dependencies]` 表）的 path 依赖只能指向
//!    workspace 成员 package 目录：仓库内 workspace 外 package（如 exclude
//!    的 fuzz/ 树）不经 `cargo metadata --no-deps` 显形，其
//!    proc-macro/build.rs/源码完全逃逸本审计，fail closed——编译器可达
//!    源码全集即本扫描的 .rs 全集。proc-macro target 一律 fail closed
//!    （宏展开期任意构造 token，文本扫描与单平台 check 编译都无法覆盖这种逃逸）。
//! 7. laneflow-format-mmap 的例外边界在本审计内闭合：manifest 卫生（与 wire
//!    同构——auto* 四键关闭、[target] 段与自动发现目录禁绝，[dependencies]
//!    恰好 memmap2/tempfile 两条钉版，resolved source/checksum 由第 1 条闭合）；
//!    `schema_codegen::check_audited_mmap_sources` 断言例外 lib.rs 恰好一次
//!    模块级 allow、一次固定只读映射调用、一处 unsafe token（strip 后计数），
//!    crate 内其他源文件零 unsafe、零 allow(unsafe_code)；crate 内全面禁止
//!    `#[path]` 模块属性、`include!` 宏、`cfg_attr`（cfg_attr 可包裹 path
//!    属性逃逸直接形态检测）与 `macro_rules!` 宏定义（元变量间接可把
//!    include! 藏出文本扫描）——禁绝后 .rs 全集即编译器可达源码全集。
//!    ADR 0031 数值例外仅包含五个登记文件，unsafe 限 lib.rs/x86.rs；禁止
//!    外部依赖、额外编译入口、build.rs、源码加载、汇编和文件级 lint 放宽，
//!    保持 unsafe_op_in_unsafe_fn forbid，源码中的单项或组级 lint 属性不得降低
//!    该约束。数值与 ISA 正确性由差异测试/CodeQL 复核。
//!    laneflow-os-probe 例外：manifest 形状精确匹配（auto* 关闭、唯一登记的
//!    单测试 target 且 harness = false、cfg(windows) 下钉版 windows-sys 与四个 feature、
//!    Linux 下钉版 rustix `param`、唯一 dev 依赖钉版 stats_alloc、无 build 脚本）；
//!    源文件全集等于登记清单，unsafe 只在 src/windows.rs 且恰为 5 处登记表达式，
//!    全 crate 禁源码加载、间接、lint 放宽、汇编、自写 FFI 与 transmute；
//!    `crates/` 下生产依赖不得引用本 crate（dev 依赖除外）；同一检查也覆盖
//!    安全 crate laneflow-host-observe（host-observe.md §2）。
//! 8. 仓库 cargo config 卫生：`.cargo/config.toml`（及旧式 `.cargo/config`）
//!    若存在，禁止一切可替换 CI 检查执行语义的键——`[env]` 段（经
//!    `cargo run` 进程环境投毒 hermetic 嵌套 cargo 的 HOME/CARGO_HOME
//!    配置发现，装载仓库控制的 rustc-wrapper 剥离尾参 `-F`）、任意层级
//!    `runner` 键（替换 `cargo run`/`cargo test` 的可执行文件启动；立即
//!    退出 0 的 runner 让全部测试与审计空转通过）、`[build]` 的
//!    rustc/rustc-wrapper/rustc-workspace-wrapper（替换或包装编译器，
//!    可剥离 lint 参数或给审计器构建换源）。审计器自身引导同样免疫：
//!    ci.yml 的 wire audit 步骤从仓库外 cwd 以 --manifest-path 构建
//!    xtask（cargo 配置按 cwd 向上发现，仓库 config 不参与）并直接执行
//!    二进制（不经 runner）。
//!
//! 残余信任边界（本模块不尝试自审）：本检查步骤的定义（.github/workflows/）、
//! xtask 源码（含 wire_pins 钉版副本）与依赖政策配置（deny.toml）可被 PR
//! 修改，现由普通 PR review 守住；是否以 CODEOWNERS + code owner review
//! 强制，按 ADR 0027 另开治理 Issue 评估（#579）。mmap 例外 crate 的
//! backing 私有性防不同 UID 的外部进程与意外误用；同 UID 的恶意代码
//! （无论同进程或跨进程——枚举 /proc/self/fd 或 /proc/<pid>/fd 重开
//! backing、/proc/<pid>/mem 或 ptrace 读写地址空间）不在防御范围：
//! Unix 安全模型以 UID 为边界，同 UID 即同安全域，且此类内省对一切
//! Rust 抽象（含 owned memory）同样成立，Rust 生态一致视其为模型外
//! （详见 laneflow-format-mmap 模块文档的威胁模型节）。
//!
//! doctest 出界声明：rustdoc 不为 doctest crate 应用包级 lint
//! （cargo/rustc 现行语义），doctest 中的 unsafe 不经第 4/6 条闭合。
//! doctest 是测试/文档代码、不进发布产物，unsafe 边界保护的是上线代码
//! 路径；且 forbid 成员现存大量合法 doctest，禁令在工程上不可行。该类
//! 向量归人评审，不叠加扫描器。
//!
//! 冻结声明（第十六轮评审后封版）：宏展开组合学（元变量碎片拼装等）与
//! 恶意 PR 载荷类向量至此封版。本检查职能是防意外与防供应链漂移；防恶意
//! PR 载荷由人评审与 CODEOWNERS 治理（#579）负责审查。后续同类发现引用本段
//! 处置，不再逐轮叠加扫描器。

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use crate::schema_codegen;

/// resolved 依赖钉版四元组：package/version/checksum 钉死，source 必须来自
/// crates.io registry。`[patch.crates-io]` 换名替换或 registry 漂移都会被拒绝。
struct LockfilePin {
    package: &'static str,
    version: &'static str,
    checksum: &'static str,
    /// 为真时同名 package 允许存在其他版本（其他依赖引入），只要求钉版版本
    /// 恰有一条记录且 source/checksum 一致；为假时同名 package 必须唯一。
    allow_other_versions: bool,
}

const LOCKFILE_REGISTRY_SOURCE: &str = "registry+https://github.com/rust-lang/crates.io-index";

/// resolved 钉版清单：flatbuffers 是 wire 生成物运行时；memmap2/tempfile 是
/// mmap 例外 crate 的全部依赖（manifest 拼写钉版之外，resolved source/checksum
/// 也在此闭合）；windows-sys/rustix/stats_alloc 是 os-probe 例外 crate 的全部
/// 直接依赖，前两者在锁文件中另有其他依赖引入的版本，只钉所用版本。升级任一
/// 钉版必须在同一 PR 更新本表，diff 随评审可见。
const LOCKFILE_PINS: [LockfilePin; 6] = [
    LockfilePin {
        package: "flatbuffers",
        version: schema_codegen::FLATBUFFERS_VERSION,
        checksum: "35f6839d7b3b98adde531effaf34f0c2badc6f4735d26fe74709d8e513a96ef3",
        allow_other_versions: false,
    },
    LockfilePin {
        package: "memmap2",
        version: "0.9.12",
        checksum: "6b0ca1155a9ecc25aa12e8313a119f32edf0255fea2f44839c4ac0a12b2ac157",
        allow_other_versions: false,
    },
    LockfilePin {
        package: "tempfile",
        version: "3.27.0",
        checksum: "32497e9a4c7b38532efcdebeef879707aa9f794296a4f0244f6f69e9bc8574bd",
        allow_other_versions: false,
    },
    LockfilePin {
        package: "windows-sys",
        version: PROBE_WINDOWS_SYS_VERSION,
        checksum: "ae137229bcbd6cdf0f7b80a31df61766145077ddf49416a728b02cb3921ff3fc",
        allow_other_versions: true,
    },
    LockfilePin {
        package: "rustix",
        version: PROBE_RUSTIX_VERSION,
        checksum: "78fc28619c8989d5a51b5e9d2aa50debdfbb0ede0659b117f31a1bf800072f51",
        allow_other_versions: true,
    },
    LockfilePin {
        package: "stats_alloc",
        version: PROBE_STATS_ALLOC_VERSION,
        checksum: "5c0e04424e733e69714ca1bbb9204c1a57f09f5493439520f9f68c132ad25eec",
        allow_other_versions: false,
    },
];

/// os-probe 例外 crate 的依赖钉版（manifest 拼写与 resolved 记录共用）。
const PROBE_WINDOWS_SYS_VERSION: &str = "0.61.2";
const PROBE_RUSTIX_VERSION: &str = "1.1.7";
const PROBE_STATS_ALLOC_VERSION: &str = "0.1.10";
/// os-probe.md §2 登记的 windows-sys feature（按字典序）。
const PROBE_WINDOWS_SYS_FEATURES: [&str; 4] = [
    "Win32_Foundation",
    "Win32_System_Power",
    "Win32_System_ProcessStatus",
    "Win32_System_Threading",
];

/// wire crate 包装器 lib.rs 的钉版副本（与 crate 内文件字节相等）。
const ROAD_EDITING_WIRE_LIB_RS_PIN: &str = include_str!("wire_pins/road_editing_wire_lib.rs");
const RUNTIME_SNAPSHOT_WIRE_LIB_RS_PIN: &str =
    include_str!("wire_pins/runtime_snapshot_wire_lib.rs");

/// wire crate 生成 .rs 的 sha256 钉版：字节正确性在 required check（本审计）
/// 内闭合；schema+flatc → bytes 的语义对应另由 clean-regeneration 证明。
/// 更新常量时取提交文件的 LF 字节；Windows flatc 临时输出的 CRLF 在 clean-regeneration 中归一化。
const ROAD_EDITING_GENERATED_RS_SHA256: &str =
    "abeff119cd230a1c6bbfc05f5dae7c66ecffb9792527c639e2e8b34d5cf9fce4";
const RUNTIME_SNAPSHOT_GENERATED_RS_SHA256: &str =
    "e08ff21b7f2bf6356fe82afb75f60d2ed9251a780da7d1439068efdf8a32bbf5";

/// 分类断言：workspace 内唯一登记的手写 unsafe 例外 crate（平台私有临时文件
/// staging + 只读映射）。它与两个 wire crate 构成 `allow` 登记名单；新增
/// allow crate 必须在 `require_expected_classification` 登记，登记变更随 PR 评审。
const AUDITED_MMAP_PACKAGE_NAME: &str = "laneflow-format-mmap";

/// hermetic 编译前必须剔除的精确环境变量：它们能把 rustc 二进制、wrapper 或
/// 额外 rustflags 注入编译命令行。job 级 `RUSTC_WRAPPER`（如 sccache）在此被
/// 剔除，`SCCACHE_*` 配置随之对 hermetic 编译惰性（#1071 评估记录 §2/§7）。
const HERMETIC_SCRUB_ENV_EXACT: [&str; 10] = [
    "RUSTFLAGS",
    "CARGO_ENCODED_RUSTFLAGS",
    "CARGO_BUILD_RUSTFLAGS",
    "CARGO_BUILD_RUSTC",
    "CARGO_BUILD_RUSTC_WRAPPER",
    "CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER",
    "RUSTC",
    "RUSTC_WRAPPER",
    "RUSTC_WORKSPACE_WRAPPER",
    "RUSTC_BOOTSTRAP",
];

/// 精确名单之外，按 cargo 配置环境变量命名规则剔除
/// `CARGO_TARGET_<TRIPLE>_RUSTFLAGS`（triple 任意）。
fn is_hermetic_scrubbed_env_key(key: &str) -> bool {
    HERMETIC_SCRUB_ENV_EXACT.contains(&key)
        || (key.starts_with("CARGO_TARGET_") && key.ends_with("_RUSTFLAGS"))
}

/// wire / 工具链审计入口：依次闭合仓库 cargo config 卫生、Cargo.lock 钉版、wire 与 mmap 例外 manifest 卫生、包装器与生成物钉版比对、workspace unsafe 边界（文本扫描与 hermetic 编译）。
///
/// 格式派生值检查不在这里：它由 CI 的独立 job 执行 `format-derived --check`，
/// 与本审计并行（#1785）。
pub(crate) fn run() -> Result<(), String> {
    let repository_root =
        std::env::current_dir().map_err(|error| format!("无法解析仓库根目录: {error}"))?;
    audit_repository(&repository_root)?;
    Ok(())
}

fn audit_repository(repository_root: &Path) -> Result<(), String> {
    require_repository_root(repository_root)?;
    check_repo_cargo_config_hygiene(repository_root)?;
    check_lockfile_pins(repository_root)?;
    schema_codegen::check_handwritten_wire_sources(repository_root)?;
    check_wire_manifest_hygiene(repository_root)?;
    check_mmap_manifest_hygiene(repository_root)?;
    check_probe_manifest_hygiene(repository_root)?;
    check_wire_lib_rs_pins(repository_root)?;
    check_generated_rs_pins(repository_root)?;
    schema_codegen::check_audited_mmap_sources(repository_root)?;
    schema_codegen::check_audited_motion_sources(repository_root)?;
    schema_codegen::check_audited_probe_sources(repository_root)?;
    check_tool_only_consumers(repository_root)?;
    check_workspace_unsafe_boundary(repository_root)?;
    println!(
        "wire 工具链审计已通过：仓库 cargo config 卫生闭合（禁 `[env]` 段、`runner` 键与 `[build]` 编译器替换/包装键，env 继承链与执行语义替换无从投毒检查），flatbuffers/memmap2/tempfile resolved 钉版闭合（version+source+checksum），wire crate 与 mmap 例外 crate manifest 卫生闭合（auto* 自动 target 发现关闭、[target] 段与自动发现目录禁绝、依赖表钉版），wire 包装器/生成物钉版闭合，mmap 例外源码复核闭合（含 #[path]/include!/cfg_attr/macro_rules 加载与间接禁令、path 属性 walker 补充检查），os-probe 例外闭合（manifest 形状与依赖钉版、源文件清单、5 处登记 unsafe 表达式），os-probe 与 host-observe 不得被生产 crate 引用，workspace unsafe 分类断言闭合（forbid/allow 两级，proc-macro target 一律 fail closed），forbid 成员禁 build 脚本且 target 源一律 .rs 且位于包根内，全 .rs 文本扫描零 unsafe token（strip 注释与字面量，覆盖全部 cfg 分支）且源码加载指令受限（裸 include 标识符禁绝、path 目标限包内相对 .rs）且裸 global_asm 标识符禁绝，forbid 成员与根 manifest [workspace.dependencies] 的 path 依赖限 workspace 成员，forbid 成员全部 target（默认+全特性双配置，含 example）通过 hermetic `-F` 编译（含三路注入金丝雀复核）"
    );
    Ok(())
}

fn require_repository_root(root: &Path) -> Result<(), String> {
    for path in ["Cargo.toml", "Cargo.lock"] {
        if !root.join(path).is_file() {
            return Err(format!("必须从 LaneFlow 仓库根目录运行；缺少 `{path}`"));
        }
    }
    Ok(())
}

/// 仓库 cargo config 卫生：`.cargo/config.toml`（及旧式 `.cargo/config`）若
/// 存在，禁止一切可替换 CI 检查执行语义的键：
///
/// - `[env]` 段：cargo 把它注入它启动的进程（含 `cargo run` 启动的 xtask
///   自身）；hermetic 嵌套 cargo 继承被投毒的 HOME / CARGO_HOME 后会发现
///   仓库控制的 `$HOME/.cargo/config.toml`，进而装载 rustc-wrapper 剥离
///   尾参 `-F`。嵌套命令的仓库外 cwd 只挡住 cwd 向上的配置发现，挡不住
///   这条 env 继承链——故在源头禁绝。
/// - 任意层级的 `runner` 键（`[target.<triple>]` / `[target.'cfg()']`）：
///   runner 替换 `cargo run`/`cargo test` 的可执行文件启动方式；一个立即
///   退出 0 的 runner 脚本可让全部 workspace 测试与审计二进制空转通过，
///   required check 保持绿色。
/// - `[build]` 的 `rustc` / `rustc-wrapper` / `rustc-workspace-wrapper`：
///   替换或包装编译器，可剥离 lint 参数或给 `cargo build -p xtask` 的
///   审计器二进制换源。
///
/// 审计器自身引导（构建并运行 xtask 的 workflow 步骤）同样免疫上述配置：
/// 见 .github/workflows/ci.yml 的 Check wire toolchain audit 步骤（仓库外
/// cwd 构建 + 直接执行二进制）。存在但不可读、TOML 解析失败均 fail closed。
fn check_repo_cargo_config_hygiene(repository_root: &Path) -> Result<(), String> {
    for name in ["config.toml", "config"] {
        let path = repository_root.join(".cargo").join(name);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(format!("无法读取 `{}`: {error}", path.display())),
        };
        let config: toml::Table = text.parse().map_err(|error| {
            format!(
                "仓库 cargo config `{}` TOML 解析失败（fail closed）: {error}",
                path.display()
            )
        })?;
        if config.contains_key("env") {
            return Err(format!(
                "仓库 cargo config `{}` 禁止 `[env]` 段：其可经 `cargo run` 进程环境投毒 hermetic 嵌套 cargo 的配置发现（HOME/CARGO_HOME），装载仓库控制的 rustc-wrapper 剥离尾参 `-F`",
                path.display()
            ));
        }
        if let Some(runner_path) = find_runner_key(&config, ".cargo") {
            return Err(format!(
                "仓库 cargo config `{}` 禁止 `{runner_path}`：runner 可让 `cargo run`/`cargo test` 空转退出 0，全部测试与审计在 required check 绿色下被跳过",
                path.display()
            ));
        }
        if let Some(build) = config.get("build").and_then(toml::Value::as_table) {
            for key in ["rustc", "rustc-wrapper", "rustc-workspace-wrapper"] {
                if build.contains_key(key) {
                    return Err(format!(
                        "仓库 cargo config `{}` 禁止 `[build] {key}`：替换或包装编译器可剥离 lint 参数或给审计器构建换源",
                        path.display()
                    ));
                }
            }
        }
    }
    Ok(())
}

/// 递归查找 TOML 表中任意层级的 `runner` 键，返回点分路径供报错。
/// cargo config 中 `runner` 只在 `[target.*]` 下有意义，但递归全表扫描
/// 简单且 fail closed——其他段不存在合法的 `runner` 键。
fn find_runner_key(table: &toml::Table, prefix: &str) -> Option<String> {
    for (key, value) in table {
        let path = format!("{prefix}.{key}");
        if key == "runner" {
            return Some(path);
        }
        if let Some(nested) = value.as_table()
            && let Some(found) = find_runner_key(nested, &path)
        {
            return Some(found);
        }
    }
    None
}

fn check_lockfile_pins(repository_root: &Path) -> Result<(), String> {
    let lock_text = fs::read_to_string(repository_root.join("Cargo.lock"))
        .map_err(|error| format!("无法读取 workspace Cargo.lock: {error}"))?;
    for pin in &LOCKFILE_PINS {
        require_lockfile_pin(&lock_text, pin)?;
    }
    Ok(())
}

/// 断言 workspace Cargo.lock 中被钉版依赖恰好有一条 resolved 记录，且
/// version/source/checksum 与钉版常量完全一致——`[patch.crates-io]` 换名替换
/// 或 registry 漂移都在这里被拒绝。只扫描根 workspace 的 lock。
fn require_lockfile_pin(lock_text: &str, pin: &LockfilePin) -> Result<(), String> {
    let mut found = 0usize;
    for block in lock_text.split("[[package]]").skip(1) {
        if lock_string_value(block, "name") != Some(pin.package) {
            continue;
        }
        if pin.allow_other_versions && lock_string_value(block, "version") != Some(pin.version) {
            continue;
        }
        found += 1;
        let version = lock_string_value(block, "version")
            .ok_or_else(|| format!("Cargo.lock 的 {} package 缺少 version", pin.package))?;
        if version != pin.version {
            return Err(format!(
                "Cargo.lock {} resolved version 不匹配：预期 `{}`，实际 `{version}`",
                pin.package, pin.version
            ));
        }
        let source = lock_string_value(block, "source").ok_or_else(|| {
            format!(
                "Cargo.lock 的 {} package 缺少 source（必须来自 crates.io registry）",
                pin.package
            )
        })?;
        if source != LOCKFILE_REGISTRY_SOURCE {
            return Err(format!(
                "Cargo.lock {} source 不匹配：预期 `{LOCKFILE_REGISTRY_SOURCE}`，实际 `{source}`",
                pin.package
            ));
        }
        let checksum = lock_string_value(block, "checksum")
            .ok_or_else(|| format!("Cargo.lock 的 {} package 缺少 checksum", pin.package))?;
        if checksum != pin.checksum {
            return Err(format!(
                "Cargo.lock {} checksum 不匹配：预期 `{}`，实际 `{checksum}`；升级钉版时必须同步更新 xtask 审计常量",
                pin.package, pin.checksum
            ));
        }
    }
    match found {
        0 if pin.allow_other_versions => Err(format!(
            "Cargo.lock 缺少 {} {} package（钉版版本必须存在）",
            pin.package, pin.version
        )),
        0 => Err(format!("Cargo.lock 缺少 {} package", pin.package)),
        1 => Ok(()),
        _ => Err(format!(
            "Cargo.lock 含有 {found} 个 {} package，resolved 钉版审计要求唯一",
            pin.package
        )),
    }
}

/// 读取 `[[package]]` block 内首个 `key = "..."` 的字符串值。
fn lock_string_value<'a>(block: &'a str, key: &str) -> Option<&'a str> {
    for raw_line in block.lines() {
        let line = raw_line.trim();
        let Some((actual_key, value)) = line.split_once('=') else {
            continue;
        };
        if actual_key.trim() != key {
            continue;
        }
        let value = value.trim();
        return value.strip_prefix('"')?.strip_suffix('"');
    }
    None
}

fn wire_families() -> [&'static schema_codegen::WireFamily; 2] {
    [
        &schema_codegen::ROAD_EDITING,
        &schema_codegen::RUNTIME_SNAPSHOT,
    ]
}

fn check_wire_manifest_hygiene(repository_root: &Path) -> Result<(), String> {
    for family in wire_families() {
        let manifest_text = fs::read_to_string(repository_root.join(family.wire_manifest_path))
            .map_err(|error| format!("无法读取 `{}`: {error}", family.wire_manifest_path))?;
        require_wire_manifest_hygiene(
            &manifest_text,
            &repository_root.join(family.wire_package_root),
            family.wire_manifest_path,
        )?;
    }
    Ok(())
}

/// wire manifest 卫生：真 TOML 解析（点号键 / 引号键 / 转义键 / 内联表统一由
/// 解析器归一化，解析失败 fail closed）；[package] 必须存在且不得声明 build
/// 脚本键，auto* 四键必须显式关闭（Cargo 自动 target 发现不经 manifest 段
/// 即成编译入口）；[lib] 必须固定指向 src/lib.rs 包装器（否则 lib.rs 钉版
/// 失去意义）；不得声明 [target] 段（target 条件依赖表逃逸顶层依赖钉版）；
/// package 根目录不得存在 build.rs 与 src/bin/、tests/、benches/、examples/
/// 目录（纵深：即使 auto* 键被移除，目录缺席也使自动发现无物可发现）。
fn require_wire_manifest_hygiene(
    manifest_text: &str,
    package_root: &Path,
    label: &str,
) -> Result<(), String> {
    let manifest: toml::Table = manifest_text
        .parse()
        .map_err(|error| format!("wire manifest `{label}` TOML 解析失败，无法静态审计: {error}"))?;
    let package = manifest
        .get("package")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| format!("wire manifest `{label}` 缺少 [package] 段"))?;
    if package.contains_key("build") {
        return Err(format!("wire manifest `{label}` 不得声明 build 脚本键"));
    }
    for key in ["autobins", "autotests", "autoexamples", "autobenches"] {
        if package.get(key).and_then(toml::Value::as_bool) != Some(false) {
            return Err(format!(
                "wire manifest `{label}` 的 [package] 必须显式 `{key} = false`（关闭 Cargo 自动 target 发现）"
            ));
        }
    }
    let lib_path = manifest
        .get("lib")
        .and_then(toml::Value::as_table)
        .and_then(|lib| lib.get("path"))
        .and_then(toml::Value::as_str)
        .ok_or_else(|| format!("wire manifest `{label}` 缺少 [lib].path"))?;
    if lib_path != "src/lib.rs" {
        return Err(format!(
            "wire manifest `{label}` 的 [lib].path 必须固定为 `src/lib.rs`，实际 `{lib_path}`"
        ));
    }
    // wire crate 只许 [lib] 包装器一个 target：AllowGenerated 分类不参与 hermetic
    // 编译，任何额外 target 段都会成为不受 lint 约束的编译入口。
    for section in ["bin", "test", "bench", "example"] {
        if manifest.get(section).is_some() {
            return Err(format!(
                "wire manifest `{label}` 不得声明 {section} target 段（wire crate 只许 [lib] 包装器）"
            ));
        }
    }
    if manifest.contains_key("target") {
        return Err(format!(
            "wire manifest `{label}` 不得声明 [target] 段（target 条件依赖表逃逸顶层依赖钉版）"
        ));
    }
    require_wire_flatbuffers_dep(&manifest, label)?;
    if package_root.join("build.rs").is_file() {
        return Err(format!("wire package `{label}` 不得包含 build.rs"));
    }
    for directory in ["src/bin", "tests", "benches", "examples"] {
        if package_root.join(directory).is_dir() {
            return Err(format!(
                "wire package `{label}` 不得包含 `{directory}/` 目录（自动发现的 target 不经 manifest 段即成编译入口）"
            ));
        }
    }
    Ok(())
}

/// wire crate 依赖表钉版：[dependencies] 必须恰好一条 flatbuffers，且为恰三键
/// 内联表形态（version 精确钉版 / default-features = false / features = ["std"]）。
/// 键数不符即拒绝——`package = "..."` 改名注入会多出第四键；[dev-dependencies]
/// 与 [build-dependencies] 段必须不存在（wire crate 无 dev/build 依赖面）。
fn require_wire_flatbuffers_dep(manifest: &toml::Table, label: &str) -> Result<(), String> {
    let dependencies = manifest
        .get("dependencies")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| format!("wire manifest `{label}` 缺少 [dependencies] 段"))?;
    if dependencies.len() != 1 {
        return Err(format!(
            "wire manifest `{label}` 的 [dependencies] 必须恰好一条 flatbuffers，实际 {} 条",
            dependencies.len()
        ));
    }
    let flatbuffers = dependencies
        .get("flatbuffers")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| format!("wire manifest `{label}` 的 flatbuffers 依赖必须是内联表形态"))?;
    if flatbuffers.len() != 3 {
        return Err(format!(
            "wire manifest `{label}` 的 flatbuffers 依赖必须恰好 version/default-features/features 三键（禁止 `package` 改名等注入），实际 {} 键",
            flatbuffers.len()
        ));
    }
    let expected_version = format!("={}", schema_codegen::FLATBUFFERS_VERSION);
    let version = flatbuffers
        .get("version")
        .and_then(toml::Value::as_str)
        .ok_or_else(|| format!("wire manifest `{label}` 的 flatbuffers 依赖缺少 version 键"))?;
    if version != expected_version {
        return Err(format!(
            "wire manifest `{label}` 的 flatbuffers version 必须精确钉为 `{expected_version}`，实际 `{version}`"
        ));
    }
    if flatbuffers
        .get("default-features")
        .and_then(toml::Value::as_bool)
        != Some(false)
    {
        return Err(format!(
            "wire manifest `{label}` 的 flatbuffers 依赖必须 `default-features = false`"
        ));
    }
    let features = flatbuffers
        .get("features")
        .and_then(toml::Value::as_array)
        .ok_or_else(|| format!("wire manifest `{label}` 的 flatbuffers 依赖缺少 features 键"))?;
    if features.len() != 1 || features[0].as_str() != Some("std") {
        return Err(format!(
            "wire manifest `{label}` 的 flatbuffers 依赖 features 必须恰好 `[\"std\"]`"
        ));
    }
    for section in ["dev-dependencies", "build-dependencies"] {
        if manifest.contains_key(section) {
            return Err(format!(
                "wire manifest `{label}` 不得声明 [{section}] 段（wire crate 无 dev/build 依赖面）"
            ));
        }
    }
    Ok(())
}

/// mmap 例外 crate 的 manifest 卫生：与 wire crate 同构——[package] 必须存在、
/// 不得声明 build 脚本键、auto* 四键必须显式关闭；[lib] 固定指向 src/lib.rs、
/// 不得声明额外 target 段与 [target] 段；package 根目录不得存在 build.rs 与
/// src/bin/、tests/、benches/、examples/ 目录；[dependencies] 必须恰好两条钉版：
/// `memmap2 = { version = "=0.9.12", default-features = false }`（恰两键）与
/// `tempfile = "=3.27.0"`；无 dev/build 依赖段。resolved source/checksum 钉版
/// 由 `check_lockfile_pins` 闭合。
fn check_mmap_manifest_hygiene(repository_root: &Path) -> Result<(), String> {
    let manifest_path = "crates/laneflow-format-mmap/Cargo.toml";
    let manifest_text = fs::read_to_string(repository_root.join(manifest_path))
        .map_err(|error| format!("无法读取 `{manifest_path}`: {error}"))?;
    let manifest: toml::Table = manifest_text.parse().map_err(|error| {
        format!("mmap 例外 manifest `{manifest_path}` TOML 解析失败，无法静态审计: {error}")
    })?;
    let package = manifest
        .get("package")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| format!("mmap 例外 manifest `{manifest_path}` 缺少 [package] 段"))?;
    if package.contains_key("build") {
        return Err(format!(
            "mmap 例外 manifest `{manifest_path}` 不得声明 build 脚本键"
        ));
    }
    for key in ["autobins", "autotests", "autoexamples", "autobenches"] {
        if package.get(key).and_then(toml::Value::as_bool) != Some(false) {
            return Err(format!(
                "mmap 例外 manifest `{manifest_path}` 的 [package] 必须显式 `{key} = false`（关闭 Cargo 自动 target 发现）"
            ));
        }
    }
    let lib_path = manifest
        .get("lib")
        .and_then(toml::Value::as_table)
        .and_then(|lib| lib.get("path"))
        .and_then(toml::Value::as_str)
        .ok_or_else(|| format!("mmap 例外 manifest `{manifest_path}` 缺少 [lib].path"))?;
    if lib_path != "src/lib.rs" {
        return Err(format!(
            "mmap 例外 manifest `{manifest_path}` 的 [lib].path 必须固定为 `src/lib.rs`，实际 `{lib_path}`"
        ));
    }
    for section in ["bin", "test", "bench", "example"] {
        if manifest.get(section).is_some() {
            return Err(format!(
                "mmap 例外 manifest `{manifest_path}` 不得声明 {section} target 段（例外 crate 只许 [lib] 一个编译入口）"
            ));
        }
    }
    if manifest.contains_key("target") {
        return Err(format!(
            "mmap 例外 manifest `{manifest_path}` 不得声明 [target] 段（target 条件依赖表逃逸顶层依赖钉版）"
        ));
    }
    let dependencies = manifest
        .get("dependencies")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| format!("mmap 例外 manifest `{manifest_path}` 缺少 [dependencies] 段"))?;
    if dependencies.len() != 2 {
        return Err(format!(
            "mmap 例外 manifest `{manifest_path}` 的 [dependencies] 必须恰好 memmap2/tempfile 两条，实际 {} 条",
            dependencies.len()
        ));
    }
    let memmap2 = dependencies
        .get("memmap2")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| {
            format!("mmap 例外 manifest `{manifest_path}` 的 memmap2 依赖必须是内联表形态")
        })?;
    if memmap2.len() != 2
        || memmap2.get("version").and_then(toml::Value::as_str) != Some("=0.9.12")
        || memmap2
            .get("default-features")
            .and_then(toml::Value::as_bool)
            != Some(false)
    {
        return Err(format!(
            "mmap 例外 manifest `{manifest_path}` 的 memmap2 依赖必须恰好为 `version = \"=0.9.12\", default-features = false` 两键（禁止 `package` 改名等注入）"
        ));
    }
    if dependencies.get("tempfile").and_then(toml::Value::as_str) != Some("=3.27.0") {
        return Err(format!(
            "mmap 例外 manifest `{manifest_path}` 的 tempfile 依赖必须精确钉为 `\"=3.27.0\"`"
        ));
    }
    for section in ["dev-dependencies", "build-dependencies"] {
        if manifest.contains_key(section) {
            return Err(format!(
                "mmap 例外 manifest `{manifest_path}` 不得声明 [{section}] 段（例外 crate 无 dev/build 依赖面）"
            ));
        }
    }
    if repository_root
        .join("crates/laneflow-format-mmap")
        .join("build.rs")
        .is_file()
    {
        return Err(format!(
            "mmap 例外 package `{manifest_path}` 不得包含 build.rs"
        ));
    }
    for directory in ["src/bin", "tests", "benches", "examples"] {
        if repository_root
            .join("crates/laneflow-format-mmap")
            .join(directory)
            .is_dir()
        {
            return Err(format!(
                "mmap 例外 package `{manifest_path}` 不得包含 `{directory}/` 目录（自动发现的 target 不经 manifest 段即成编译入口）"
            ));
        }
    }
    Ok(())
}

/// os-probe 例外 crate 的 manifest 卫生（os-probe.md §2、§4.3）：顶层段只许
/// package/lib/test/target/dev-dependencies/lints；auto* 关闭、无 build 键；
/// [lib] 固定 src/lib.rs；唯一测试 target 为登记文件；无
/// [dependencies] 与 [build-dependencies]；[target] 恰为 cfg(windows) 下钉版
/// windows-sys（四个 feature）与 Linux 下钉版 rustix `param`；唯一 dev 依赖为
/// 钉版 stats_alloc；lint 只许 crate 级 unsafe_code allow 与
/// unsafe_op_in_unsafe_fn forbid。package 根不得有 build.rs 与自动发现目录。
fn check_probe_manifest_hygiene(repository_root: &Path) -> Result<(), String> {
    let manifest_path = schema_codegen::AUDITED_PROBE_MANIFEST_PATH;
    let text = fs::read_to_string(repository_root.join(manifest_path))
        .map_err(|error| format!("无法读取 `{manifest_path}`: {error}"))?;
    require_probe_manifest_hygiene(
        &text,
        &repository_root.join(schema_codegen::AUDITED_PROBE_PACKAGE_ROOT),
    )
}

fn require_probe_manifest_hygiene(text: &str, package_root: &Path) -> Result<(), String> {
    let label = "os-probe 例外 manifest";
    let manifest: toml::Table = text
        .parse()
        .map_err(|error| format!("{label} TOML 解析失败，无法静态审计: {error}"))?;
    let allowed_sections = [
        "package",
        "lib",
        "test",
        "target",
        "dev-dependencies",
        "lints",
    ];
    if let Some(section) = manifest
        .keys()
        .find(|key| !allowed_sections.contains(&key.as_str()))
    {
        return Err(format!("{label} 不得声明 [{section}] 段"));
    }
    let package = manifest
        .get("package")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| format!("{label} 缺少 [package] 段"))?;
    if package.get("name").and_then(toml::Value::as_str)
        != Some(schema_codegen::AUDITED_PROBE_PACKAGE_NAME)
    {
        return Err(format!(
            "{label} 的包名必须为 `{}`",
            schema_codegen::AUDITED_PROBE_PACKAGE_NAME
        ));
    }
    if package.contains_key("build") {
        return Err(format!("{label} 不得声明 build 脚本键"));
    }
    for key in ["autobins", "autotests", "autoexamples", "autobenches"] {
        if package.get(key).and_then(toml::Value::as_bool) != Some(false) {
            return Err(format!("{label} 的 [package] 必须显式 `{key} = false`"));
        }
    }
    let lib = manifest
        .get("lib")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| format!("{label} 缺少 [lib] 段"))?;
    if lib.get("path").and_then(toml::Value::as_str) != Some("src/lib.rs")
        || lib
            .keys()
            .any(|key| !["name", "path"].contains(&key.as_str()))
    {
        return Err(format!(
            "{label} 的 [lib] 只许 name 与固定为 `src/lib.rs` 的 path"
        ));
    }
    let tests = manifest
        .get("test")
        .and_then(toml::Value::as_array)
        .ok_or_else(|| format!("{label} 缺少登记的 [[test]] target"))?;
    let registered_test = tests.len() == 1
        && tests[0].as_table().is_some_and(|test| {
            test.len() == 3
                && test.get("name").and_then(toml::Value::as_str) == Some("read_without_allocation")
                && test.get("path").and_then(toml::Value::as_str)
                    == Some("tests/read_without_allocation.rs")
                && test.get("harness").and_then(toml::Value::as_bool) == Some(false)
        });
    if !registered_test {
        return Err(format!(
            "{label} 的 [[test]] 必须恰为登记的 read_without_allocation（tests/read_without_allocation.rs，harness = false，不得设置其他键）"
        ));
    }
    let target = manifest
        .get("target")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| format!("{label} 缺少 [target] 平台依赖段"))?;
    let windows_cfg = "cfg(windows)";
    let linux_cfg = "cfg(target_os = \"linux\")";
    if target.len() != 2 || !target.contains_key(windows_cfg) || !target.contains_key(linux_cfg) {
        return Err(format!(
            "{label} 的 [target] 必须恰为 `{windows_cfg}` 与 `{linux_cfg}` 两段"
        ));
    }
    let windows_sys_version = format!("={PROBE_WINDOWS_SYS_VERSION}");
    require_probe_platform_dependency(
        target.get(windows_cfg),
        "windows-sys",
        &windows_sys_version,
        &PROBE_WINDOWS_SYS_FEATURES,
        label,
    )?;
    let rustix_version = format!("={PROBE_RUSTIX_VERSION}");
    require_probe_platform_dependency(
        target.get(linux_cfg),
        "rustix",
        &rustix_version,
        &["param"],
        label,
    )?;
    let dev = manifest
        .get("dev-dependencies")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| format!("{label} 缺少 [dev-dependencies] 段"))?;
    let stats_alloc_version = format!("={PROBE_STATS_ALLOC_VERSION}");
    if dev.len() != 1
        || dev.get("stats_alloc").and_then(toml::Value::as_str)
            != Some(stats_alloc_version.as_str())
    {
        return Err(format!(
            "{label} 的 [dev-dependencies] 必须恰为 `stats_alloc = \"{stats_alloc_version}\"`"
        ));
    }
    let lints = manifest
        .get("lints")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| format!("{label} 缺少 [lints] 段"))?;
    let rust = lints.get("rust").and_then(toml::Value::as_table);
    let expected_lints = lints.len() == 1
        && rust.is_some_and(|rust| {
            rust.len() == 2
                && rust.get("unsafe_code").and_then(toml::Value::as_str) == Some("allow")
                && rust
                    .get("unsafe_op_in_unsafe_fn")
                    .and_then(toml::Value::as_str)
                    == Some("forbid")
        });
    if !expected_lints {
        return Err(format!(
            "{label} 的 [lints] 必须恰为 `[lints.rust] unsafe_code = \"allow\"` 与 `unsafe_op_in_unsafe_fn = \"forbid\"`"
        ));
    }
    if package_root.join("build.rs").is_file() {
        return Err(format!("{label} 的 package 不得包含 build.rs"));
    }
    for directory in ["src/bin", "benches", "examples"] {
        if package_root.join(directory).is_dir() {
            return Err(format!("{label} 的 package 不得包含 `{directory}/` 目录"));
        }
    }
    Ok(())
}

/// 平台段必须恰为 `dependencies` 下一条内联表依赖：精确钉版、关闭默认 feature、
/// feature 集合与登记一致，不得有 `package` 改名等其他键。
fn require_probe_platform_dependency(
    section: Option<&toml::Value>,
    name: &str,
    version: &str,
    features: &[&str],
    label: &str,
) -> Result<(), String> {
    let error = || {
        format!(
            "{label} 的 {name} 平台依赖必须恰为 `{{ version = \"{version}\", default-features = false, features = {features:?} }}`"
        )
    };
    let section = section.and_then(toml::Value::as_table).ok_or_else(error)?;
    if section.len() != 1 {
        return Err(error());
    }
    let dependencies = section
        .get("dependencies")
        .and_then(toml::Value::as_table)
        .ok_or_else(error)?;
    if dependencies.len() != 1 {
        return Err(error());
    }
    let dependency = dependencies
        .get(name)
        .and_then(toml::Value::as_table)
        .ok_or_else(error)?;
    let mut actual_features: Vec<&str> = dependency
        .get("features")
        .and_then(toml::Value::as_array)
        .ok_or_else(error)?
        .iter()
        .map(|feature| feature.as_str().ok_or_else(error))
        .collect::<Result<_, _>>()?;
    actual_features.sort_unstable();
    let mut expected_features = features.to_vec();
    expected_features.sort_unstable();
    if dependency.len() != 3
        || dependency.get("version").and_then(toml::Value::as_str) != Some(version)
        || dependency
            .get("default-features")
            .and_then(toml::Value::as_bool)
            != Some(false)
        || actual_features != expected_features
    {
        return Err(error());
    }
    Ok(())
}

/// 只许 `tools/` 下的 crate 依赖、或作为 dev-dependency 引用的 package，及其设计
/// 依据：os-probe 含受审计 `unsafe`（os-probe.md §2）；host-observe 枚举进程、
/// 启动外部命令并读取机器标识（host-observe.md §2）。
const TOOL_ONLY_PACKAGES: &[(&str, &str)] = &[
    (schema_codegen::AUDITED_PROBE_PACKAGE_NAME, "os-probe.md §2"),
    ("laneflow-host-observe", "host-observe.md §2"),
];

/// 根 manifest `[workspace.dependencies]` 中指向受限 package 的依赖名，及其所指
/// package 与设计依据。
type ToolOnlyAlias = (String, (&'static str, &'static str));

/// `crates/` 下 workspace 成员的生产依赖（dependencies、build-dependencies 及其
/// target 条件形态）不得引用 [`TOOL_ONLY_PACKAGES`]；dev 依赖除外。经根
/// `[workspace.dependencies]` 改名再以 `workspace = true` 继承的形态同样拒绝：
/// 先解析根 manifest 中指向这些 package 的全部依赖名。
fn check_tool_only_consumers(repository_root: &Path) -> Result<(), String> {
    let root_manifest = fs::read_to_string(repository_root.join("Cargo.toml"))
        .map_err(|error| format!("无法读取根 Cargo.toml: {error}"))?;
    let aliases = tool_only_workspace_aliases(&root_manifest)?;
    let crates_root = repository_root
        .join("crates")
        .canonicalize()
        .map_err(|error| format!("无法解析 crates 目录: {error}"))?;
    for manifest in schema_codegen::workspace_manifest_paths(repository_root)? {
        let manifest = manifest
            .canonicalize()
            .map_err(|error| format!("无法解析 `{}`: {error}", manifest.display()))?;
        if !manifest.starts_with(&crates_root) {
            continue;
        }
        let text = fs::read_to_string(&manifest)
            .map_err(|error| format!("无法读取 `{}`: {error}", manifest.display()))?;
        require_no_tool_only_production_dependency(
            &text,
            &manifest.display().to_string(),
            &aliases,
        )?;
    }
    Ok(())
}

/// 依赖条目直接指向的受限 package：依赖名即包名，或 `package` 改名为包名。
fn names_tool_only(key: &str, value: &toml::Value) -> Option<(&'static str, &'static str)> {
    let renamed = value
        .as_table()
        .and_then(|dependency| dependency.get("package"))
        .and_then(toml::Value::as_str);
    TOOL_ONLY_PACKAGES
        .iter()
        .find(|(package, _)| key == *package || renamed == Some(*package))
        .copied()
}

fn tool_only_workspace_aliases(root_manifest: &str) -> Result<Vec<ToolOnlyAlias>, String> {
    let manifest: toml::Table = root_manifest
        .parse()
        .map_err(|error| format!("根 Cargo.toml TOML 解析失败: {error}"))?;
    Ok(manifest
        .get("workspace")
        .and_then(toml::Value::as_table)
        .and_then(|workspace| workspace.get("dependencies"))
        .and_then(toml::Value::as_table)
        .map(|dependencies| {
            dependencies
                .iter()
                .filter_map(|(key, value)| {
                    names_tool_only(key, value).map(|hit| (key.clone(), hit))
                })
                .collect()
        })
        .unwrap_or_default())
}

fn require_no_tool_only_production_dependency(
    text: &str,
    label: &str,
    workspace_aliases: &[ToolOnlyAlias],
) -> Result<(), String> {
    let manifest: toml::Table = text
        .parse()
        .map_err(|error| format!("成员 manifest `{label}` TOML 解析失败: {error}"))?;
    let mut tables: Vec<&toml::Table> = Vec::new();
    for section in ["dependencies", "build-dependencies"] {
        if let Some(table) = manifest.get(section).and_then(toml::Value::as_table) {
            tables.push(table);
        }
    }
    if let Some(targets) = manifest.get("target").and_then(toml::Value::as_table) {
        for platform in targets.values().filter_map(toml::Value::as_table) {
            for section in ["dependencies", "build-dependencies"] {
                if let Some(table) = platform.get(section).and_then(toml::Value::as_table) {
                    tables.push(table);
                }
            }
        }
    }
    for table in tables {
        for (key, value) in table {
            let inherited = value
                .as_table()
                .and_then(|dependency| dependency.get("workspace"))
                .and_then(toml::Value::as_bool)
                == Some(true);
            let aliased = || {
                workspace_aliases
                    .iter()
                    .find(|(alias, _)| alias == key)
                    .map(|(_, hit)| *hit)
            };
            let hit = names_tool_only(key, value).or_else(|| inherited.then(aliased).flatten());
            if let Some((package, reference)) = hit {
                return Err(format!(
                    "生产 crate `{label}` 不得依赖 `{package}`（只许 tools/ 下的 crate 依赖或作为 dev-dependency 引用，{reference}）"
                ));
            }
        }
    }
    Ok(())
}

/// wire crate 的手写载体只有包装器 lib.rs；它与钉版副本字节相等，因此
/// 其中不可能出现未审计内容。合法变更（flatc 升级导致模块形态变化等）必须
/// 在同一 PR 同步更新钉版副本，diff 随评审可见。
fn check_wire_lib_rs_pins(repository_root: &Path) -> Result<(), String> {
    for (family, pin) in [
        (&schema_codegen::ROAD_EDITING, ROAD_EDITING_WIRE_LIB_RS_PIN),
        (
            &schema_codegen::RUNTIME_SNAPSHOT,
            RUNTIME_SNAPSHOT_WIRE_LIB_RS_PIN,
        ),
    ] {
        let lib_rs_path = repository_root
            .join(family.wire_package_root)
            .join("src")
            .join("lib.rs");
        let actual = fs::read(&lib_rs_path)
            .map_err(|error| format!("无法读取 `{}`: {error}", lib_rs_path.display()))?;
        if actual != pin.as_bytes() {
            return Err(format!(
                "wire crate `{}` 的 src/lib.rs 与钉版副本 xtask/src/wire_pins/ 不符；合法变更需在同一 PR 更新钉版副本",
                family.wire_package_name
            ));
        }
    }
    Ok(())
}

/// 生成 .rs 钉版：把换行规范化为 LF 后，读入两个 wire family 的生成物并比对 sha256 常量。
/// 生成物是 clean-regeneration 的对象，但本审计不依赖 CI 时再生成一次——
/// 常量即钉版；flatc 升级等合法再生成必须在同一 PR 更新常量，diff 随评审可见。
fn check_generated_rs_pins(repository_root: &Path) -> Result<(), String> {
    use sha2::Digest;
    for (family, expected) in [
        (
            &schema_codegen::ROAD_EDITING,
            ROAD_EDITING_GENERATED_RS_SHA256,
        ),
        (
            &schema_codegen::RUNTIME_SNAPSHOT,
            RUNTIME_SNAPSHOT_GENERATED_RS_SHA256,
        ),
    ] {
        let generated_path = repository_root.join(family.checked_rust_path);
        let bytes = fs::read(&generated_path)
            .map_err(|error| format!("无法读取 `{}`: {error}", generated_path.display()))?;
        let canonical = schema_codegen::canonical_generated_source(&bytes)?;
        let digest: [u8; 32] = sha2::Sha256::digest(&canonical).into();
        let mut actual = String::with_capacity(64);
        for byte in digest {
            use std::fmt::Write;
            write!(&mut actual, "{byte:02x}").expect("写入 String 不会失败");
        }
        if actual != expected {
            return Err(format!(
                "生成物 `{}` 的 sha256 与钉版常量不符（预期 `{expected}`，实际 `{actual}`）；合法再生成需在同一 PR 更新 xtask 审计常量",
                family.checked_rust_path
            ));
        }
    }
    Ok(())
}

/// workspace 成员的 unsafe lint 分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UnsafeLevel {
    /// 继承 workspace `unsafe_code = "forbid"`：hermetic 尾参 `-F`。
    Forbid,
    /// 自有 `[lints.rust] unsafe_code = "allow"` 的登记例外：两个纯生成物 wire
    /// crate（边界由钉版与 clean-regeneration 闭合）、手写 mmap 例外与
    /// ADR 0031 数值 crate（精确源文件/无依赖/源码加载禁令复核）。不参与 -F 编译。
    Allow,
}

impl UnsafeLevel {
    fn tail_flag(self) -> Option<&'static str> {
        match self {
            UnsafeLevel::Forbid => Some("-F"),
            UnsafeLevel::Allow => None,
        }
    }
}

/// 真 TOML 解析成员 manifest 的 lint 分类；未分类形态 fail closed。
/// `unsafe_code = "deny"` 不再是可登记形态：中间档既允许文件级 allow 覆盖，
/// 又制造"非 forbid 也非钉版"的模糊地带，已随 mmap 例外独立成 crate 删除。
fn classify_member_lints(manifest_text: &str, label: &str) -> Result<UnsafeLevel, String> {
    let manifest: toml::Table = manifest_text
        .parse()
        .map_err(|error| format!("成员 manifest `{label}` TOML 解析失败: {error}"))?;
    let Some(lints) = manifest.get("lints").and_then(toml::Value::as_table) else {
        return Err(format!(
            "成员 manifest `{label}` 没有 [lints] 段，无法分类 unsafe 边界，fail closed"
        ));
    };
    if lints.get("workspace").and_then(toml::Value::as_bool) == Some(true) {
        return Ok(UnsafeLevel::Forbid);
    }
    match lints
        .get("rust")
        .and_then(toml::Value::as_table)
        .and_then(|rust| rust.get("unsafe_code"))
        .and_then(toml::Value::as_str)
    {
        Some("allow") => Ok(UnsafeLevel::Allow),
        _ => Err(format!(
            "成员 manifest `{label}` 的 [lints] 既非 workspace 继承也非已登记的 unsafe_code allow 形态，fail closed"
        )),
    }
}

/// 断言 allow 集与登记名单（两个 wire、mmap 与 ADR 0031 数值 crate）
/// 完全一致；任何新增例外或改类都使审计失败。
fn require_expected_classification(classified: &[(String, UnsafeLevel)]) -> Result<(), String> {
    let mut allow: Vec<&str> = classified
        .iter()
        .filter(|(_, level)| *level == UnsafeLevel::Allow)
        .map(|(name, _)| name.as_str())
        .collect();
    allow.sort_unstable();
    let mut expected_allow: Vec<&str> = wire_families()
        .map(|family| family.wire_package_name)
        .to_vec();
    expected_allow.push(AUDITED_MMAP_PACKAGE_NAME);
    expected_allow.push(schema_codegen::AUDITED_MOTION_PACKAGE_NAME);
    expected_allow.push(schema_codegen::AUDITED_PROBE_PACKAGE_NAME);
    expected_allow.sort_unstable();
    if allow != expected_allow {
        return Err(format!(
            "workspace unsafe_code = \"allow\" crate 集合 {allow:?} 与登记名单 {expected_allow:?} 不符；`allow` 只许登记的 wire/mmap/SIMD 数值 crate 使用，新增例外必须在 xtask 审计常量登记并随 PR 评审"
        ));
    }
    Ok(())
}

/// 单个编译调用形态：`--lib`（无名字）或 `--bin` / `--test` / `--bench` /
/// `--example`（带名）。`required_features` 非空的 target 在默认特性集下不可
/// 编译（cargo 直接拒绝），默认集那遍跳过，由全特性集那遍覆盖。
#[derive(Debug, PartialEq, Eq)]
struct TargetInvocation {
    flag: &'static str,
    name: Option<String>,
    label: String,
    required_features: Vec<String>,
}

/// workspace 成员 package（来自 cargo metadata）。
#[derive(Debug)]
struct MemberPackage {
    name: String,
    manifest_path: PathBuf,
    targets: Vec<TargetInvocation>,
    /// metadata 中出现 custom-build target 即本 package 含 build 脚本（自动
    /// 发现或 manifest `build` 键均在此显形）。forbid 成员禁止 build 脚本：
    /// build.rs 可向 OUT_DIR 生成文本扫描不可见的 Rust 源码。
    has_build_script: bool,
}

/// 词法归一化路径（不触文件系统）：折叠 `.` 与 `..`，`..` 越过根 fail
/// closed。用于把 cargo metadata 报告的绝对路径约束在 package 目录内；
/// 符号链接逃逸不在此建模（需评审配合，属残余信任边界）。
fn lexically_normalized(path: &Path, label: &str) -> Result<PathBuf, String> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !normalized.pop() {
                    return Err(format!(
                        "{label} `{}` 的 `..` 越过根，fail closed",
                        path.display()
                    ));
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    Ok(normalized)
}

/// 从 workspace cargo metadata（--no-deps）解析全部成员的 name/manifest_path/
/// 编译 target。每个 target 的 src_path 必须是 .rs 扩展名（非 .rs 源逃逸
/// forbid 文本扫描，fail closed）；custom-build 不可单独编译，记录到
/// has_build_script 后跳过；proc-macro 一律 fail closed（宏展开期任意构造
/// token，文本扫描与单平台 check 编译都无法覆盖这种逃逸）；lib/bin/test/bench/example
/// 全部纳入 hermetic 编译；未知 kind fail closed。
fn parse_workspace_members(metadata: &serde_json::Value) -> Result<Vec<MemberPackage>, String> {
    let packages = metadata
        .get("packages")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "workspace cargo metadata 缺少 packages 数组".to_string())?;
    let mut members = Vec::new();
    for package in packages {
        let name = package
            .get("name")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| "workspace metadata package 缺少 name".to_string())?
            .to_string();
        let manifest_path = package
            .get("manifest_path")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| format!("workspace metadata package `{name}` 缺少 manifest_path"))?;
        let targets = package
            .get("targets")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| format!("workspace metadata package `{name}` 缺少 targets 数组"))?;
        let mut invocations = Vec::new();
        let mut has_build_script = false;
        let package_dir = lexically_normalized(
            Path::new(manifest_path).parent().ok_or_else(|| {
                format!("workspace metadata package `{name}` 的 manifest 路径没有父目录")
            })?,
            "metadata manifest_path",
        )?;
        for target in targets {
            let target_name = target
                .get("name")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    format!("workspace metadata package `{name}` 的 target 缺少 name")
                })?;
            let kinds: Vec<&str> = target
                .get("kind")
                .and_then(serde_json::Value::as_array)
                .map(|kinds| kinds.iter().filter_map(serde_json::Value::as_str).collect())
                .ok_or_else(|| {
                    format!(
                        "workspace metadata package `{name}` 的 target `{target_name}` 缺少 kind"
                    )
                })?;
            let src_path = target
                .get("src_path")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    format!(
                        "workspace metadata package `{name}` 的 target `{target_name}` 缺少 src_path"
                    )
                })?;
            // 非 .rs target 源（如 `[lib] path = "src/lib.txt"`）逃逸 forbid 文本
            // 扫描：cfg 门控 unsafe 可藏在扫描面之外进入其他平台的编译单元。
            if Path::new(src_path).extension() != Some(OsStr::new("rs")) {
                return Err(format!(
                    "workspace package `{name}` 的 target `{target_name}` 源文件 `{src_path}` 不是 .rs 扩展名，fail closed"
                ));
            }
            // src_path 还必须落在 package 目录内：`[lib] path = "../../x.rs"`
            // 形态让 cargo 编译包外文件，逃逸 forbid 文本扫描面（本扫描只覆盖
            // package 目录树）。词法归一化后判定；符号链接逃逸不在此建模。
            let canonical_src = lexically_normalized(Path::new(src_path), "metadata src_path")?;
            if !canonical_src.starts_with(&package_dir) {
                return Err(format!(
                    "workspace package `{name}` 的 target `{target_name}` 源文件 `{src_path}` 逃逸 package 目录，fail closed"
                ));
            }
            if kinds.contains(&"custom-build") {
                has_build_script = true;
                continue;
            }
            // proc-macro 在宏展开期任意构造 token：unsafe 可由字符串残片拼出
            // 文本扫描面，再经 cfg 门控避开 check 配置（debug_assertions 开）
            // 的 lint——文本扫描与单平台 check 编译都无法覆盖这种逃逸。本 workspace
            // 没有合法 proc-macro，一律 fail closed；引入需先改设计并更新
            // 本审计。
            if kinds.contains(&"proc-macro") {
                return Err(format!(
                    "workspace package `{name}` 的 target `{target_name}` 是 proc-macro：宏展开期可任意构造 token 逃逸文本扫描与 lint 配置，fail closed"
                ));
            }
            let required_features = match target.get("required-features") {
                None => Vec::new(),
                Some(value) => value
                    .as_array()
                    .ok_or_else(|| {
                        format!(
                            "workspace metadata package `{name}` 的 target `{target_name}` required-features 不是数组，fail closed"
                        )
                    })?
                    .iter()
                    .map(|feature| {
                        feature.as_str().map(str::to_string).ok_or_else(|| {
                            format!(
                                "workspace metadata package `{name}` 的 target `{target_name}` required-features 含非字符串项，fail closed"
                            )
                        })
                    })
                    .collect::<Result<Vec<_>, _>>()?,
            };
            let (flag, name, label) = if kinds.contains(&"lib") {
                ("--lib", None, "lib".to_string())
            } else if kinds.contains(&"bin") {
                (
                    "--bin",
                    Some(target_name.to_string()),
                    format!("bin `{target_name}`"),
                )
            } else if kinds.contains(&"test") {
                (
                    "--test",
                    Some(target_name.to_string()),
                    format!("test `{target_name}`"),
                )
            } else if kinds.contains(&"bench") {
                (
                    "--bench",
                    Some(target_name.to_string()),
                    format!("bench `{target_name}`"),
                )
            } else if kinds.contains(&"example") {
                (
                    "--example",
                    Some(target_name.to_string()),
                    format!("example `{target_name}`"),
                )
            } else {
                return Err(format!(
                    "workspace package `{name}` 的 target `{target_name}` kind {kinds:?} 未知，fail closed"
                ));
            };
            invocations.push(TargetInvocation {
                flag,
                name,
                label,
                required_features,
            });
        }
        members.push(MemberPackage {
            name,
            manifest_path: PathBuf::from(manifest_path),
            targets: invocations,
            has_build_script,
        });
    }
    if members.is_empty() {
        return Err("workspace cargo metadata 不含任何 package，fail closed".to_string());
    }
    Ok(members)
}

fn check_workspace_unsafe_boundary(repository_root: &Path) -> Result<(), String> {
    let audit_root =
        std::env::temp_dir().join(format!("laneflow-wire-audit-{}", std::process::id()));
    if audit_root.exists() {
        fs::remove_dir_all(&audit_root)
            .map_err(|error| format!("无法清理审计临时目录 `{}`: {error}", audit_root.display()))?;
    }
    fs::create_dir_all(&audit_root)
        .map_err(|error| format!("无法创建审计临时目录 `{}`: {error}", audit_root.display()))?;
    let result = run_workspace_unsafe_boundary(repository_root, &audit_root);
    let _ = fs::remove_dir_all(&audit_root);
    result
}

fn run_workspace_unsafe_boundary(repository_root: &Path, audit_root: &Path) -> Result<(), String> {
    run_injection_canaries(audit_root)?;
    let root_manifest = repository_root.join("Cargo.toml");
    let metadata = run_hermetic_metadata(&root_manifest, audit_root)?;
    let members = parse_workspace_members(&metadata)?;
    let mut classified = Vec::with_capacity(members.len());
    for member in &members {
        let manifest_text = fs::read_to_string(&member.manifest_path).map_err(|error| {
            format!(
                "无法读取成员 manifest `{}`: {error}",
                member.manifest_path.display()
            )
        })?;
        let level =
            classify_member_lints(&manifest_text, &member.manifest_path.display().to_string())?;
        classified.push((member.name.clone(), level));
    }
    require_expected_classification(&classified)?;
    check_forbid_textual_boundary(&members, &classified)?;
    check_forbid_path_dependencies(&members, &classified, repository_root)?;
    let target_dir = repository_root.join("target");
    for (member, (_, level)) in members.iter().zip(classified.iter()) {
        let Some(flag) = level.tail_flag() else {
            continue;
        };
        for target in &member.targets {
            // 默认特性集与全特性集各跑一遍：`cfg(feature)` 与
            // `cfg(not(feature))` 互补分支都要经过不可覆盖的 lint。
            // 带 required-features 的 target 默认集下不可编译，由全集那遍覆盖。
            for (all_features, config_label) in [(false, "默认特性集"), (true, "全特性集")]
            {
                if !all_features && !target.required_features.is_empty() {
                    continue;
                }
                let output = run_unsafe_level_compile(UnsafeCompile {
                    root_manifest: &root_manifest,
                    package_name: &member.name,
                    target_dir: &target_dir,
                    work_dir: audit_root,
                    target_flag: target.flag,
                    target_name: target.name.as_deref(),
                    level_flag: flag,
                    extra_env: &[],
                    locked: true,
                    all_features,
                })?;
                if !output.status.success() {
                    return Err(format!(
                        "workspace 成员 `{}` target `{}`（{config_label}）未通过 hermetic `{flag} unsafe_code` 编译：\n{}",
                        member.name,
                        target.label,
                        stderr_tail(&output)
                    ));
                }
            }
        }
    }
    Ok(())
}

/// forbid 集文本边界：每个 forbid 成员 package 目录下全部 .rs（含 tests、
/// benches、examples——cfg 门控、release profile 与非 Linux 平台分支在文本
/// 层面无差别覆盖），strip 注释与字符串/字符字面量后不得出现 `unsafe`
/// token 或 `allow(unsafe_code)`。与 hermetic `-F` 编译（宏展开维度 + lint
/// 不可覆盖语义）叠加：宏展开 unsafe 由编译抓，cfg 门控 unsafe 由本扫描抓。
///
/// forbid 成员一律禁止 build 脚本：build.rs 可向 OUT_DIR 生成文本扫描不可见
/// 的 Rust 源码，cfg 门控 unsafe 经 `include!` 挂接即逃逸本扫描。metadata
/// custom-build target 与 package 根 build.rs 文件双通道断言（前者覆盖
/// manifest `build = "..."` 改名路径，后者检查可被自动发现的 build.rs）。
///
/// 源码加载指令同受限：`include!` 全面禁止（workspace 内零合法用法）；
/// path 属性（含 `cfg_attr(...)` 包裹形态）的目标必须是以 `.rs` 结尾的包内
/// 相对路径（无 `..`、无盘符/绝对前缀、无反斜杠）——保证编译器可达源码
/// 全集就是本扫描的 .rs 全集。检测经词法感知 walker
/// （`schema_codegen::check_path_attribute_values`），注释与字面量里的
/// 字样不触发误判。
///
/// 裸 `global_asm` 标识符同禁：`global_asm!` 不要求 unsafe 块，活动分支由
/// hermetic `-F unsafe_code` 编译拒绝，非活动 cfg 分支不进当前编译单元，
/// 单平台编译抓不住，只能由本文本层拒绝；直接调用、限定路径、别名导入与
/// 本地回调传参都必然在源码中留下该标识符。正常宏回调（`$m!` 转写）合法，
/// 危险标识符按名检查。
fn check_forbid_textual_boundary(
    members: &[MemberPackage],
    classified: &[(String, UnsafeLevel)],
) -> Result<(), String> {
    for (member, (_, level)) in members.iter().zip(classified.iter()) {
        if *level != UnsafeLevel::Forbid {
            continue;
        }
        let package_root = member
            .manifest_path
            .parent()
            .ok_or_else(|| format!("成员 `{}` 的 manifest 路径没有父目录", member.name))?;
        if member.has_build_script {
            return Err(format!(
                "forbid 成员 `{}` 不得含 build 脚本（metadata 出现 custom-build target）：build.rs 可生成文本扫描不可见的 Rust 源码，fail closed",
                member.name
            ));
        }
        if package_root.join("build.rs").is_file() {
            return Err(format!(
                "forbid 成员 `{}` 的 package 根目录不得存在 build.rs：build 脚本可生成文本扫描不可见的 Rust 源码",
                member.name
            ));
        }
        let mut sources = Vec::new();
        schema_codegen::collect_extension_files(package_root, OsStr::new("rs"), &mut sources)?;
        for source in sources {
            let text = fs::read_to_string(&source)
                .map_err(|error| format!("无法读取 `{}`: {error}", source.display()))?;
            let code = schema_codegen::strip_non_code(&text);
            if schema_codegen::count_unsafe_tokens(&code) != 0
                || code.contains("allow(unsafe_code)")
            {
                return Err(format!(
                    "forbid 成员 `{}` 的源文件含 unsafe token 或 allow(unsafe_code)（strip 注释与字面量后判定）：`{}`",
                    member.name,
                    source.display()
                ));
            }
            if schema_codegen::contains_include_identifier(&code) {
                return Err(format!(
                    "forbid 成员 `{}` 的源文件含裸 `include` 标识符（直接调用与元变量碎片拼装形态一并禁绝；workspace 内零合法用法；`include_str!`/`include_bytes!` 是不同标识符，不受影响）：`{}`",
                    member.name,
                    source.display()
                ));
            }
            if schema_codegen::contains_global_asm_identifier(&code) {
                return Err(format!(
                    "forbid 成员 `{}` 的源文件含裸 `global_asm` 标识符（`global_asm!` 无需 unsafe 块，非活动 cfg 分支不进编译单元；直接调用、限定路径、别名导入与本地回调传参形态一并禁绝）：`{}`",
                    member.name,
                    source.display()
                ));
            }
            schema_codegen::check_path_attribute_values(
                &text,
                &format!("forbid 成员 `{}`", member.name),
                schema_codegen::PathAttributePolicy::PackageRelativeRs,
            )?;
        }
    }
    Ok(())
}

/// forbid 成员（及 workspace 根 manifest 的 [workspace.dependencies]）的
/// path 依赖只能指向 workspace 成员 package 目录：仓库内 workspace 外的
/// package（如 exclude 的 fuzz/ 树）不经 `cargo metadata --no-deps` 显形，
/// 其 proc-macro/build.rs/源码完全逃逸本审计，却会在 forbid 成员的编译中
/// 参与展开。目标目录不存在的 path 依赖由 cargo 自身报错；此处只做词法
/// 归一化后的成员集合比对。
fn check_forbid_path_dependencies(
    members: &[MemberPackage],
    classified: &[(String, UnsafeLevel)],
    repository_root: &Path,
) -> Result<(), String> {
    let mut member_dirs = Vec::with_capacity(members.len());
    for member in members {
        let dir = member
            .manifest_path
            .parent()
            .ok_or_else(|| format!("成员 `{}` 的 manifest 路径没有父目录", member.name))?;
        member_dirs.push(lexically_normalized(dir, "成员 manifest 路径")?);
    }
    for (member, (_, level)) in members.iter().zip(classified.iter()) {
        if *level != UnsafeLevel::Forbid {
            continue;
        }
        let package_dir = member
            .manifest_path
            .parent()
            .expect("manifest 父目录已断言");
        let manifest_text = fs::read_to_string(&member.manifest_path).map_err(|error| {
            format!(
                "无法读取成员 manifest `{}`: {error}",
                member.manifest_path.display()
            )
        })?;
        let manifest: toml::Table = manifest_text.parse().map_err(|error| {
            format!(
                "成员 `{}` 的 manifest TOML 解析失败（fail closed）: {error}",
                member.name
            )
        })?;
        check_dependency_tables(&manifest, &member.name, package_dir, &member_dirs)?;
    }
    let root_text = fs::read_to_string(repository_root.join("Cargo.toml"))
        .map_err(|error| format!("无法读取 workspace 根 manifest: {error}"))?;
    let root: toml::Table = root_text
        .parse()
        .map_err(|error| format!("workspace 根 manifest TOML 解析失败（fail closed）: {error}"))?;
    if let Some(workspace) = root.get("workspace").and_then(toml::Value::as_table) {
        check_dependency_tables(
            workspace,
            "workspace 根 manifest",
            repository_root,
            &member_dirs,
        )?;
    }
    Ok(())
}

/// 检查依赖表（`[dependencies]` / `[dev-dependencies]` / `[build-dependencies]`
/// 与 `[target.*]` 条件段内的同名单元）中的 path 依赖目标。
fn check_dependency_tables(
    table: &toml::Table,
    owner: &str,
    base_dir: &Path,
    member_dirs: &[PathBuf],
) -> Result<(), String> {
    for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(deps) = table.get(section).and_then(toml::Value::as_table) {
            check_path_entries(deps, section, owner, base_dir, member_dirs)?;
        }
    }
    if let Some(targets) = table.get("target").and_then(toml::Value::as_table) {
        for spec in targets.values() {
            if let Some(spec_table) = spec.as_table() {
                check_dependency_tables(spec_table, owner, base_dir, member_dirs)?;
            }
        }
    }
    Ok(())
}

fn check_path_entries(
    deps: &toml::Table,
    section: &str,
    owner: &str,
    base_dir: &Path,
    member_dirs: &[PathBuf],
) -> Result<(), String> {
    for (name, entry) in deps {
        let Some(path) = entry
            .as_table()
            .and_then(|table| table.get("path"))
            .and_then(toml::Value::as_str)
        else {
            continue;
        };
        let resolved = lexically_normalized(&base_dir.join(path), "path 依赖目标")?;
        if !member_dirs.contains(&resolved) {
            return Err(format!(
                "`{owner}` 的 [{section}] 依赖 `{name}` 的 path `{path}` 指向非 workspace 成员目录：仓库内 workspace 外 package（如 exclude 的 fuzz/ 树）逃逸审计视野，fail closed"
            ));
        }
    }
    Ok(())
}

/// 构造剔除注入向量后的 cargo 命令。cwd 固定为审计临时目录（仓库外），
/// 使仓库内 .cargo/config.toml 不参与配置发现；`[env]` 经 `cargo run`
/// 进程环境继承的 HOME/CARGO_HOME 投毒链路由
/// [`check_repo_cargo_config_hygiene`] 在源头禁绝。
fn hermetic_cargo_command(work_dir: &Path) -> Command {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);
    command.current_dir(work_dir);
    for key in HERMETIC_SCRUB_ENV_EXACT {
        command.env_remove(key);
    }
    let patterned: Vec<std::ffi::OsString> = std::env::vars_os()
        .map(|(key, _)| key)
        .filter(|key| key.to_str().is_some_and(is_hermetic_scrubbed_env_key))
        .collect();
    for key in patterned {
        command.env_remove(key);
    }
    command
}

struct UnsafeCompile<'a> {
    root_manifest: &'a Path,
    package_name: &'a str,
    target_dir: &'a Path,
    work_dir: &'a Path,
    target_flag: &'a str,
    target_name: Option<&'a str>,
    level_flag: &'a str,
    extra_env: &'a [(&'a str, &'a str)],
    locked: bool,
    all_features: bool,
}

/// 以尾参 `-F` / `-D unsafe_code` 编译指定成员 target。尾参位于 rustc 命令行
/// 最末，优先级高于 manifest [lints]、env rustflags 与 .cargo/config.toml
/// rustflags（由金丝雀逐次运行复核）。`all_features` 控制是否带
/// `--all-features`：默认特性集与全特性集互补，`cfg(feature)` /
/// `cfg(not(feature))` 两支都可能藏 unsafe，调用方须两种配置各跑一遍。
/// 返回完整 Output 由调用方判定成败。
fn run_unsafe_level_compile(request: UnsafeCompile<'_>) -> Result<Output, String> {
    let mut command = hermetic_cargo_command(request.work_dir);
    command.args(["rustc", "--profile", "check"]);
    if request.all_features {
        command.arg("--all-features");
    }
    if request.locked {
        command.arg("--locked");
    }
    command
        .arg("--manifest-path")
        .arg(request.root_manifest)
        .arg("-p")
        .arg(request.package_name)
        .arg(request.target_flag);
    if let Some(name) = request.target_name {
        command.arg(name);
    }
    command
        .arg("--target-dir")
        .arg(request.target_dir)
        .arg("--")
        .args([request.level_flag, "unsafe_code"]);
    for (key, value) in request.extra_env {
        command.env(key, value);
    }
    command
        .output()
        .map_err(|error| format!("无法启动 hermetic cargo 编译: {error}"))
}

fn run_hermetic_metadata(
    root_manifest: &Path,
    work_dir: &Path,
) -> Result<serde_json::Value, String> {
    let output = hermetic_cargo_command(work_dir)
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--locked",
            "--manifest-path",
        ])
        .arg(root_manifest)
        .output()
        .map_err(|error| format!("无法读取 workspace cargo metadata: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "workspace cargo metadata 失败，exit={}，stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| format!("workspace cargo metadata 不是有效 JSON: {error}"))
}

/// 金丝雀：一个含 unsafe 代码的最小 crate，分别以三种注入向量尝试削弱
/// forbid；三种场景都必须编译失败且 stderr 指向 unsafe，否则检查 fail closed。
const CANARY_LIB_RS: &str =
    "pub fn canary() { unsafe { let _ = std::ptr::null::<u8>().read(); } }\n";

struct InjectionCanary {
    dir_name: &'static str,
    /// 追加在 [package]/[workspace] 之后的 manifest 片段（注入向量之一）。
    manifest_extra: &'static str,
    /// 写入 <crate>/.cargo/config.toml 的内容（注入向量之一）。
    cwd_config: Option<&'static str>,
    extra_env: &'static [(&'static str, &'static str)],
    vector_label: &'static str,
}

fn run_injection_canaries(audit_root: &Path) -> Result<(), String> {
    let canaries = [
        InjectionCanary {
            dir_name: "canary-manifest-lints",
            manifest_extra: "\n[lints.rust]\nunsafe_code = \"allow\"\n",
            cwd_config: None,
            extra_env: &[],
            vector_label: "manifest [lints] 注入",
        },
        InjectionCanary {
            dir_name: "canary-env-rustflags",
            manifest_extra: "",
            cwd_config: None,
            extra_env: &[("RUSTFLAGS", "-A unsafe_code")],
            vector_label: "RUSTFLAGS 环境注入",
        },
        InjectionCanary {
            dir_name: "canary-cwd-config",
            manifest_extra: "",
            cwd_config: Some("[build]\nrustflags = [\"-A\", \"unsafe_code\"]\n"),
            extra_env: &[],
            vector_label: "cwd .cargo/config.toml 注入",
        },
    ];
    for canary in &canaries {
        let crate_dir = audit_root.join(canary.dir_name);
        fs::create_dir_all(crate_dir.join("src"))
            .map_err(|error| format!("无法创建金丝雀目录 `{}`: {error}", crate_dir.display()))?;
        let manifest = format!(
            "[package]\nname = \"{}\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[workspace]\n{}",
            canary.dir_name, canary.manifest_extra
        );
        fs::write(crate_dir.join("Cargo.toml"), manifest)
            .map_err(|error| format!("无法写入金丝雀 manifest: {error}"))?;
        fs::write(crate_dir.join("src").join("lib.rs"), CANARY_LIB_RS)
            .map_err(|error| format!("无法写入金丝雀源码: {error}"))?;
        if let Some(config) = canary.cwd_config {
            fs::create_dir_all(crate_dir.join(".cargo"))
                .map_err(|error| format!("无法创建金丝雀 .cargo 目录: {error}"))?;
            fs::write(crate_dir.join(".cargo").join("config.toml"), config)
                .map_err(|error| format!("无法写入金丝雀 .cargo/config.toml: {error}"))?;
        }
        let output = run_unsafe_level_compile(UnsafeCompile {
            root_manifest: &crate_dir.join("Cargo.toml"),
            package_name: canary.dir_name,
            target_dir: &audit_root.join(format!("{}-target", canary.dir_name)),
            work_dir: &crate_dir,
            target_flag: "--lib",
            target_name: None,
            level_flag: "-F",
            extra_env: canary.extra_env,
            locked: false,
            all_features: true,
        })?;
        if output.status.success() {
            return Err(format!(
                "wire unsafe 金丝雀（{}）编译成功：尾参 `-F unsafe_code` 未能压制注入，工具链优先级语义已改变，检查 fail closed",
                canary.vector_label
            ));
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stderr.contains("unsafe") {
            return Err(format!(
                "wire unsafe 金丝雀（{}）以非 unsafe 原因失败，无法确认检查语义，fail closed:\n{}",
                canary.vector_label,
                stderr.trim()
            ));
        }
    }
    Ok(())
}

fn stderr_tail(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    tail_truncate(stderr.trim())
}

/// 超长 stderr 截尾。from_utf8_lossy 保证有效 UTF-8，但字节切口可能落在
/// 多字节字符中间：向前推进到下一个 char 边界再切，避免 slice panic。
fn tail_truncate(trimmed: &str) -> String {
    const TAIL_LIMIT: usize = 4000;
    if trimmed.len() > TAIL_LIMIT {
        let mut start = trimmed.len() - TAIL_LIMIT;
        while !trimmed.is_char_boundary(start) {
            start += 1;
        }
        format!("…（截断）\n{}", &trimmed[start..])
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_rejects_unreferenced_handwritten_sources_in_both_wire_packages() {
        let root = std::env::temp_dir().join(format!(
            "laneflow-wire-audit-unreferenced-{}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();
        let repository = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        for name in ["Cargo.toml", "Cargo.lock"] {
            fs::copy(repository.join(name), root.join(name)).unwrap();
        }
        for family in wire_families() {
            let package = root.join(family.wire_package_root);
            fs::create_dir_all(package.join("src/generated")).unwrap();
            fs::write(package.join("src/lib.rs"), "").unwrap();
            fs::write(
                root.join(family.checked_rust_path),
                "unsafe fn generated() {}",
            )
            .unwrap();
        }
        let errors = wire_families()
            .into_iter()
            .zip(["pub unsafe fn unchecked() {}", "#![allow(unsafe_code)]"])
            .map(|(family, source)| {
                let extra = root
                    .join(family.wire_package_root)
                    .join("src")
                    .join("extra.rs");
                fs::write(&extra, source).unwrap();
                let result = audit_repository(&root);
                fs::remove_file(&extra).unwrap();
                (extra, result)
            })
            .collect::<Vec<_>>();
        fs::remove_dir_all(root).unwrap();
        for (extra, result) in errors {
            assert_eq!(
                result.unwrap_err(),
                format!(
                    "wire package 的手写 Rust 路径不得包含 unsafe：`{}`",
                    extra.display()
                )
            );
        }
    }

    #[test]
    fn motion_manifest_forbid_rejects_direct_and_group_lint_overrides() {
        let root = std::env::temp_dir().join(format!(
            "laneflow-motion-lint-canary-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src")).unwrap();
        let production_manifest: toml::Table =
            include_str!("../../crates/laneflow-motion-kernel/Cargo.toml")
                .parse()
                .unwrap();
        let mut manifest: toml::Table =
            "[package]\nname = 'motion-lint-canary'\nversion = '0.0.0'\nedition = '2024'\n"
                .parse()
                .unwrap();
        manifest.insert("lints".into(), production_manifest["lints"].clone());
        let manifest_path = root.join("Cargo.toml");
        fs::write(&manifest_path, toml::to_string(&manifest).unwrap()).unwrap();

        for (source, expected_error) in [
            (
                "pub unsafe fn load(pointer: *const u8) -> u8 { unsafe { *pointer } }",
                None,
            ),
            (
                "pub unsafe fn load(pointer: *const u8) -> u8 { *pointer }",
                Some("E0133"),
            ),
            (
                "#![allow(unsafe_op_in_unsafe_fn)]\npub unsafe fn load(pointer: *const u8) -> u8 { *pointer }",
                Some("E0453"),
            ),
            (
                "#![allow(rust_2024_compatibility)]\npub unsafe fn load(pointer: *const u8) -> u8 { *pointer }",
                Some("E0453"),
            ),
            (
                "#![warn(rust_2024_compatibility)]\npub unsafe fn load(pointer: *const u8) -> u8 { *pointer }",
                Some("E0453"),
            ),
            (
                "#![expect(rust_2024_compatibility)]\npub unsafe fn load(pointer: *const u8) -> u8 { *pointer }",
                Some("E0453"),
            ),
            (
                "#[allow(rust_2024_compatibility)]\npub unsafe fn load(pointer: *const u8) -> u8 { *pointer }",
                Some("E0453"),
            ),
        ] {
            fs::write(root.join("src/lib.rs"), source).unwrap();
            let output = hermetic_cargo_command(&root)
                .args(["check", "--offline", "--lib", "--manifest-path"])
                .arg(&manifest_path)
                .arg("--target-dir")
                .arg(root.join("target"))
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&output.stderr);
            match expected_error {
                Some(code) => {
                    assert!(!output.status.success(), "unexpected success: {source}");
                    assert!(stderr.contains(code), "{source}: {stderr}");
                    assert!(
                        stderr.contains("unsafe_op_in_unsafe_fn")
                            || stderr.contains("unsafe-op-in-unsafe-fn"),
                        "{stderr}"
                    );
                }
                None => assert!(output.status.success(), "{stderr}"),
            }
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn cargo_config_hygiene_forbids_env_section() {
        let root = std::env::temp_dir().join(format!(
            "laneflow-wire-audit-cargo-config-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        // 无 .cargo 目录：放行。
        check_repo_cargo_config_hygiene(&root).unwrap();
        let cargo_dir = root.join(".cargo");
        fs::create_dir_all(&cargo_dir).unwrap();
        // 普通段（target-dir 等）：放行。
        fs::write(
            cargo_dir.join("config.toml"),
            "[build]\ntarget-dir = \"target\"\n",
        )
        .unwrap();
        check_repo_cargo_config_hygiene(&root).unwrap();
        // [env] 段：拒绝（新旧文件名同样拒绝）。
        fs::write(
            cargo_dir.join("config.toml"),
            "[env]\nHOME = { value = \"..\", relative = true, force = true }\n",
        )
        .unwrap();
        let error = check_repo_cargo_config_hygiene(&root).unwrap_err();
        assert!(error.contains("[env]"), "{error}");
        fs::remove_file(cargo_dir.join("config.toml")).unwrap();
        fs::write(cargo_dir.join("config"), "[env]\nCARGO_HOME = \"x\"\n").unwrap();
        let error = check_repo_cargo_config_hygiene(&root).unwrap_err();
        assert!(error.contains("[env]"), "{error}");
        fs::remove_file(cargo_dir.join("config")).unwrap();
        // runner 键（替换 cargo run/test 的可执行文件启动，空转退出 0 即
        // 假绿）：直接 target 三元组与 cfg 表达式形态都拒绝。
        fs::write(
            cargo_dir.join("config.toml"),
            "[target.x86_64-unknown-linux-gnu]\nrunner = \"./noop.sh\"\n",
        )
        .unwrap();
        let error = check_repo_cargo_config_hygiene(&root).unwrap_err();
        assert!(error.contains("runner"), "{error}");
        fs::write(
            cargo_dir.join("config.toml"),
            "[target.'cfg(windows)']\nrunner = \"noop\"\n",
        )
        .unwrap();
        let error = check_repo_cargo_config_hygiene(&root).unwrap_err();
        assert!(error.contains("cfg(windows)"), "{error}");
        // [build] 编译器替换/包装键：拒绝。
        fs::write(
            cargo_dir.join("config.toml"),
            "[build]\nrustc-wrapper = \"./wrap.sh\"\n",
        )
        .unwrap();
        let error = check_repo_cargo_config_hygiene(&root).unwrap_err();
        assert!(error.contains("rustc-wrapper"), "{error}");
        fs::remove_file(cargo_dir.join("config.toml")).unwrap();
        // TOML 解析失败 fail closed。
        fs::write(cargo_dir.join("config.toml"), "[env\n").unwrap();
        assert!(check_repo_cargo_config_hygiene(&root).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn hermetic_scrub_env_key_covers_exact_and_target_patterns() {
        for key in HERMETIC_SCRUB_ENV_EXACT {
            assert!(is_hermetic_scrubbed_env_key(key), "{key} 必须剔除");
        }
        assert!(is_hermetic_scrubbed_env_key(
            "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS"
        ));
        assert!(is_hermetic_scrubbed_env_key("CARGO_TARGET_A_RUSTFLAGS"));
        for safe in [
            "PATH",
            "CARGO_HOME",
            "CARGO_TARGET_DIR",
            "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER",
            "RUSTUP_TOOLCHAIN",
            "CARGO_PROFILE_CHECK_DEBUG",
        ] {
            assert!(!is_hermetic_scrubbed_env_key(safe), "{safe} 不得剔除");
        }
    }

    const FLATBUFFERS_PIN: &LockfilePin = &LOCKFILE_PINS[0];

    fn flatbuffers_lock_block() -> String {
        format!(
            "[[package]]\nname = \"flatbuffers\"\nversion = \"{}\"\nsource = \"{LOCKFILE_REGISTRY_SOURCE}\"\nchecksum = \"{}\"\n",
            schema_codegen::FLATBUFFERS_VERSION,
            FLATBUFFERS_PIN.checksum
        )
    }

    #[test]
    fn lockfile_pin_accepts_exact_match() {
        require_lockfile_pin(&flatbuffers_lock_block(), FLATBUFFERS_PIN).unwrap();
    }

    #[test]
    fn lockfile_pin_rejects_checksum_drift() {
        let lock = format!(
            "[[package]]\nname = \"flatbuffers\"\nversion = \"{}\"\nsource = \"{LOCKFILE_REGISTRY_SOURCE}\"\nchecksum = \"{0000}\"\n",
            schema_codegen::FLATBUFFERS_VERSION
        );
        let error = require_lockfile_pin(&lock, FLATBUFFERS_PIN).unwrap_err();
        assert!(error.contains("checksum"), "{error}");
    }

    #[test]
    fn lockfile_pin_rejects_missing_and_duplicate() {
        let error =
            require_lockfile_pin("[[package]]\nname = \"serde\"\n", FLATBUFFERS_PIN).unwrap_err();
        assert!(error.contains("缺少 flatbuffers"), "{error}");
        let doubled = format!("{}{}", flatbuffers_lock_block(), flatbuffers_lock_block());
        let error = require_lockfile_pin(&doubled, FLATBUFFERS_PIN).unwrap_err();
        assert!(error.contains("唯一"), "{error}");
    }

    #[test]
    fn versioned_lockfile_pin_ignores_other_versions_but_requires_its_own() {
        let pin = LOCKFILE_PINS
            .iter()
            .find(|pin| pin.package == "windows-sys")
            .unwrap();
        let block = |version: &str, checksum: &str| {
            format!(
                "[[package]]\nname = \"windows-sys\"\nversion = \"{version}\"\nsource = \"{LOCKFILE_REGISTRY_SOURCE}\"\nchecksum = \"{checksum}\"\n"
            )
        };
        let own = block(pin.version, pin.checksum);
        let other = block("0.52.0", "00");
        require_lockfile_pin(&format!("{other}{own}"), pin).unwrap();
        let error = require_lockfile_pin(&other, pin).unwrap_err();
        assert!(error.contains("钉版版本必须存在"), "{error}");
        let error = require_lockfile_pin(&block(pin.version, "ff"), pin).unwrap_err();
        assert!(error.contains("checksum"), "{error}");
        let error = require_lockfile_pin(&format!("{own}{own}"), pin).unwrap_err();
        assert!(error.contains("唯一"), "{error}");
    }

    fn probe_manifest() -> &'static str {
        include_str!("../../tools/laneflow-os-probe/Cargo.toml")
    }

    #[test]
    fn probe_manifest_hygiene_accepts_checked_in_manifest() {
        let repository_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("xtask 必须有父目录（仓库根）");
        check_probe_manifest_hygiene(repository_root).unwrap();
    }

    #[test]
    fn probe_manifest_hygiene_rejects_dependency_feature_and_target_drift() {
        let root = std::env::temp_dir().join(format!(
            "laneflow-wire-audit-probe-hygiene-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let manifest = probe_manifest();
        let reject = |text: String, expected: &str| {
            let error = require_probe_manifest_hygiene(&text, &root).unwrap_err();
            assert!(error.contains(expected), "{expected}: {error}");
        };
        // 新增依赖：顶层 [dependencies] 段。
        reject(
            format!("{manifest}\n[dependencies]\nserde = \"1\"\n"),
            "[dependencies]",
        );
        // 多开 windows-sys feature。
        reject(
            manifest.replace(
                "\"Win32_System_Power\"]",
                "\"Win32_System_Power\", \"Win32_System_Memory\"]",
            ),
            "windows-sys",
        );
        // windows-sys 未精确钉版。
        reject(manifest.replace("\"=0.61.2\"", "\"0.61.2\""), "windows-sys");
        // rustix 打开默认 feature。
        reject(
            manifest.replace(
                &format!(
                    "rustix = {{ version = \"={PROBE_RUSTIX_VERSION}\", default-features = false"
                ),
                &format!(
                    "rustix = {{ version = \"={PROBE_RUSTIX_VERSION}\", default-features = true"
                ),
            ),
            "rustix",
        );
        // 额外平台段。
        reject(
            format!("{manifest}\n[target.'cfg(unix)'.dependencies]\nlibc = \"0.2\"\n"),
            "[target]",
        );
        // 新增 dev 依赖。
        reject(
            manifest.replace(
                "stats_alloc = \"=0.1.10\"",
                "stats_alloc = \"=0.1.10\"\nserde = \"1\"",
            ),
            "dev-dependencies",
        );
        // 测试 target 缺少 harness = false、改为 harness = true、增加其他键，或新增 target。
        reject(manifest.replace("harness = false\n", ""), "[[test]]");
        reject(
            manifest.replace("harness = false", "harness = true"),
            "[[test]]",
        );
        reject(
            manifest.replace("harness = false", "harness = false\ntest = true"),
            "[[test]]",
        );
        reject(format!("{manifest}\n[[bin]]\nname = \"x\"\n"), "[bin]");
        // 自动发现未关闭、lint 放宽。
        reject(
            manifest.replace("autotests = false", "autotests = true"),
            "autotests",
        );
        reject(
            manifest.replace(
                "unsafe_op_in_unsafe_fn = \"forbid\"",
                "unsafe_op_in_unsafe_fn = \"allow\"",
            ),
            "[lints]",
        );
        // build.rs 与自动发现目录。
        fs::write(root.join("build.rs"), "fn main() {}\n").unwrap();
        reject(manifest.to_string(), "build.rs");
        fs::remove_file(root.join("build.rs")).unwrap();
        fs::create_dir_all(root.join("examples")).unwrap();
        reject(manifest.to_string(), "examples");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn probe_sources_accept_checked_in_package() {
        let repository_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("xtask 必须有父目录（仓库根）");
        schema_codegen::check_audited_probe_sources(repository_root).unwrap();
    }

    #[test]
    fn probe_sources_reject_extra_unsafe_unregistered_file_and_ffi() {
        let windows = include_str!("../../tools/laneflow-os-probe/src/windows.rs");
        schema_codegen::check_audited_probe_source("src/windows.rs", windows).unwrap();
        // 第 6 处 unsafe。
        let extra =
            format!("{windows}\nfn extra() {{ let _ = unsafe {{ GetCurrentProcess() }}; }}\n");
        let error =
            schema_codegen::check_audited_probe_source("src/windows.rs", &extra).unwrap_err();
        assert!(error.contains("5 处登记表达式"), "{error}");
        // 改写登记表达式。
        let changed = windows.replace(
            "GetSystemPowerStatus(&mut status)",
            "GetSystemPowerStatus(pointer)",
        );
        assert!(schema_codegen::check_audited_probe_source("src/windows.rs", &changed).is_err());
        // Windows 文件之外出现 unsafe。
        let lib = include_str!("../../tools/laneflow-os-probe/src/lib.rs");
        let error = schema_codegen::check_audited_probe_source(
            "src/lib.rs",
            &format!("{lib}\nfn f() {{ unsafe {{}} }}\n"),
        )
        .unwrap_err();
        assert!(error.contains("只许出现在"), "{error}");
        // 未登记的源文件。
        let error =
            schema_codegen::check_audited_probe_source("src/extra.rs", "fn f() {}\n").unwrap_err();
        assert!(error.contains("未登记"), "{error}");
        // 自写 FFI、源码加载与 lint 放宽。
        for source in [
            "unsafe extern \"system\" { fn GetTickCount() -> u32; }\n",
            "include!(\"payload.rs\");\n",
            "#![allow(unsafe_op_in_unsafe_fn)]\n",
            "fn f() -> u32 { unsafe { std::mem::transmute(1_f32) } }\n",
        ] {
            assert!(
                schema_codegen::check_audited_probe_source("src/linux.rs", source).is_err(),
                "{source}"
            );
        }
    }

    #[test]
    fn tool_only_consumers_accept_checked_in_workspace() {
        let repository_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("xtask 必须有父目录（仓库根）");
        check_tool_only_consumers(repository_root).unwrap();
    }

    #[test]
    fn tool_only_consumers_reject_production_but_allow_dev_dependency() {
        for (package, reference) in TOOL_ONLY_PACKAGES {
            let dev = format!(
                "[package]\nname = \"c\"\n[dev-dependencies]\n{package} = {{ path = \"x\" }}\n"
            );
            require_no_tool_only_production_dependency(&dev, "c", &[]).unwrap();
            for text in [
                format!("[dependencies]\n{package} = {{ path = \"x\" }}\n"),
                format!("[build-dependencies]\n{package} = {{ path = \"x\" }}\n"),
                format!("[target.'cfg(windows)'.dependencies]\n{package} = {{ path = \"x\" }}\n"),
                format!("[dependencies]\nalias = {{ package = \"{package}\", path = \"x\" }}\n"),
            ] {
                let error =
                    require_no_tool_only_production_dependency(&text, "c", &[]).unwrap_err();
                assert!(
                    error.contains("不得依赖")
                        && error.contains(package)
                        && error.contains(reference),
                    "{error}"
                );
            }
        }
    }

    #[test]
    fn tool_only_consumers_resolve_workspace_dependency_aliases() {
        let probe = schema_codegen::AUDITED_PROBE_PACKAGE_NAME;
        let root = format!(
            "[workspace]\nmembers = []\n[workspace.dependencies]\nalias = {{ package = \"{probe}\", path = \"tools/x\" }}\nobserve = {{ package = \"laneflow-host-observe\", path = \"tools/y\" }}\nserde = \"1\"\n"
        );
        let aliases = tool_only_workspace_aliases(&root).unwrap();
        let names: Vec<&str> = aliases.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(names, ["alias", "observe"]);
        for (text, package) in [
            ("[dependencies]\nalias.workspace = true\n", probe),
            ("[dependencies]\nalias = { workspace = true }\n", probe),
            (
                "[target.'cfg(unix)'.build-dependencies]\nalias = { workspace = true, optional = true }\n",
                probe,
            ),
            (
                "[dependencies]\nobserve.workspace = true\n",
                "laneflow-host-observe",
            ),
        ] {
            let error =
                require_no_tool_only_production_dependency(text, "c", &aliases).unwrap_err();
            assert!(
                error.contains("不得依赖") && error.contains(package),
                "{text}: {error}"
            );
        }
        // 同名但不继承 workspace 的条目、其他继承依赖与 dev 依赖不受影响。
        require_no_tool_only_production_dependency(
            "[dependencies]\nalias = { path = \"x\" }\nserde.workspace = true\n[dev-dependencies]\nalias.workspace = true\nobserve.workspace = true\n",
            "c",
            &aliases,
        )
        .unwrap();
    }

    #[test]
    fn lockfile_pins_match_checked_in_lockfile() {
        let repository_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("xtask 必须有父目录（仓库根）");
        check_lockfile_pins(repository_root).unwrap();
    }

    #[test]
    fn manifest_hygiene_accepts_plain_data_crate() {
        let root = std::env::temp_dir().join(format!(
            "laneflow-wire-audit-test-hygiene-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        require_wire_manifest_hygiene(
            "[package]\nname = \"w\"\nversion = \"0.0.0\"\nedition = \"2021\"\nautobins = false\nautotests = false\nautoexamples = false\nautobenches = false\n\n[lib]\npath = \"src/lib.rs\"\n\n[dependencies]\nflatbuffers = { version = \"=25.12.19\", default-features = false, features = [\"std\"] }\n",
            &root,
            "w/Cargo.toml",
        )
        .unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn manifest_hygiene_rejects_build_key_build_rs_and_lib_path_drift() {
        let root = std::env::temp_dir().join(format!(
            "laneflow-wire-audit-test-hygiene-reject-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let error = require_wire_manifest_hygiene(
            "[package]\nname = \"w\"\nbuild = \"build.rs\"\n\n[lib]\npath = \"src/lib.rs\"\n\n[dependencies]\nflatbuffers = { version = \"=25.12.19\", default-features = false, features = [\"std\"] }\n",
            &root,
            "w/Cargo.toml",
        )
        .unwrap_err();
        assert!(error.contains("build 脚本键"), "{error}");
        let error = require_wire_manifest_hygiene(
            "[package]\nname = \"w\"\nautobins = false\nautotests = false\nautoexamples = false\nautobenches = false\n\n[lib]\npath = \"src/generated.rs\"\n\n[dependencies]\nflatbuffers = { version = \"=25.12.19\", default-features = false, features = [\"std\"] }\n",
            &root,
            "w/Cargo.toml",
        )
        .unwrap_err();
        assert!(error.contains("src/lib.rs"), "{error}");
        fs::write(root.join("build.rs"), "fn main() {}\n").unwrap();
        let error = require_wire_manifest_hygiene(
            "[package]\nname = \"w\"\nautobins = false\nautotests = false\nautoexamples = false\nautobenches = false\n\n[lib]\npath = \"src/lib.rs\"\n\n[dependencies]\nflatbuffers = { version = \"=25.12.19\", default-features = false, features = [\"std\"] }\n",
            &root,
            "w/Cargo.toml",
        )
        .unwrap_err();
        assert!(error.contains("build.rs"), "{error}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn manifest_hygiene_rejects_auto_discovery_target_table_and_directories() {
        let root = std::env::temp_dir().join(format!(
            "laneflow-wire-audit-test-hygiene-auto-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        // auto* 键缺失（默认开启自动发现）即拒绝。
        let error = require_wire_manifest_hygiene(
            "[package]\nname = \"w\"\n\n[lib]\npath = \"src/lib.rs\"\n\n[dependencies]\nflatbuffers = { version = \"=25.12.19\", default-features = false, features = [\"std\"] }\n",
            &root,
            "w/Cargo.toml",
        )
        .unwrap_err();
        assert!(error.contains("autobins"), "{error}");
        // 任一键为 true 即拒绝。
        for enabled in ["autobins", "autotests", "autoexamples", "autobenches"] {
            let mut keys = String::new();
            for key in ["autobins", "autotests", "autoexamples", "autobenches"] {
                keys.push_str(&format!("{key} = {}\n", key == enabled));
            }
            let manifest = format!(
                "[package]\nname = \"w\"\n{keys}\n[lib]\npath = \"src/lib.rs\"\n\n[dependencies]\nflatbuffers = {{ version = \"=25.12.19\", default-features = false, features = [\"std\"] }}\n"
            );
            let error =
                require_wire_manifest_hygiene(&manifest, &root, "w/Cargo.toml").unwrap_err();
            assert!(error.contains(enabled), "{error}");
        }
        // [target] 条件依赖段逃逸顶层依赖表钉版，整键禁绝。
        let error = require_wire_manifest_hygiene(
            "[package]\nname = \"w\"\nautobins = false\nautotests = false\nautoexamples = false\nautobenches = false\n\n[lib]\npath = \"src/lib.rs\"\n\n[dependencies]\nflatbuffers = { version = \"=25.12.19\", default-features = false, features = [\"std\"] }\n\n[target.'cfg(unix)'.dependencies]\nshim = { path = \"shim\" }\n",
            &root,
            "w/Cargo.toml",
        )
        .unwrap_err();
        assert!(error.contains("[target]"), "{error}");
        // 自动发现目录存在即拒绝（即使 auto* 键已关闭，纵深防御）。
        fs::create_dir_all(root.join("src/bin")).unwrap();
        let error = require_wire_manifest_hygiene(
            "[package]\nname = \"w\"\nautobins = false\nautotests = false\nautoexamples = false\nautobenches = false\n\n[lib]\npath = \"src/lib.rs\"\n\n[dependencies]\nflatbuffers = { version = \"=25.12.19\", default-features = false, features = [\"std\"] }\n",
            &root,
            "w/Cargo.toml",
        )
        .unwrap_err();
        assert!(error.contains("src/bin"), "{error}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn manifest_hygiene_fails_closed_on_unparseable_toml() {
        let root = Path::new(".");
        let error = require_wire_manifest_hygiene("[package\n", root, "w/Cargo.toml").unwrap_err();
        assert!(error.contains("TOML 解析失败"), "{error}");
        let error =
            require_wire_manifest_hygiene("[dependencies]\n", root, "w/Cargo.toml").unwrap_err();
        assert!(error.contains("[package]"), "{error}");
    }

    #[test]
    fn manifest_hygiene_rejects_extra_target_sections() {
        let root = Path::new(".");
        for section in [
            "[[bin]]\nname = \"x\"\n",
            "[[test]]\nname = \"x\"\n",
            "[[bench]]\nname = \"x\"\n",
            "[[example]]\nname = \"x\"\n",
        ] {
            let manifest = format!(
                "[package]\nname = \"w\"\nautobins = false\nautotests = false\nautoexamples = false\nautobenches = false\n\n[lib]\npath = \"src/lib.rs\"\n\n[dependencies]\nflatbuffers = {{ version = \"=25.12.19\", default-features = false, features = [\"std\"] }}\n\n{section}"
            );
            let error = require_wire_manifest_hygiene(&manifest, root, "w/Cargo.toml").unwrap_err();
            assert!(error.contains("只许 [lib] 包装器"), "{error}");
        }
    }

    #[test]
    fn manifest_hygiene_rejects_dependency_table_drift() {
        let root = Path::new(".");
        // package 改名注入：第四键触发拒绝。
        let error = require_wire_manifest_hygiene(
            "[package]\nname = \"w\"\nautobins = false\nautotests = false\nautoexamples = false\nautobenches = false\n\n[lib]\npath = \"src/lib.rs\"\n\n[dependencies]\nflatbuffers = { version = \"=25.12.19\", default-features = false, features = [\"std\"], package = \"shim\" }\n",
            root,
            "w/Cargo.toml",
        )
        .unwrap_err();
        assert!(error.contains("三键"), "{error}");
        // 多余依赖条目。
        let error = require_wire_manifest_hygiene(
            "[package]\nname = \"w\"\nautobins = false\nautotests = false\nautoexamples = false\nautobenches = false\n\n[lib]\npath = \"src/lib.rs\"\n\n[dependencies]\nflatbuffers = { version = \"=25.12.19\", default-features = false, features = [\"std\"] }\nserde = \"1\"\n",
            root,
            "w/Cargo.toml",
        )
        .unwrap_err();
        assert!(error.contains("恰好一条"), "{error}");
        // 版本未精确钉版。
        let error = require_wire_manifest_hygiene(
            "[package]\nname = \"w\"\nautobins = false\nautotests = false\nautoexamples = false\nautobenches = false\n\n[lib]\npath = \"src/lib.rs\"\n\n[dependencies]\nflatbuffers = { version = \"25.12.19\", default-features = false, features = [\"std\"] }\n",
            root,
            "w/Cargo.toml",
        )
        .unwrap_err();
        assert!(error.contains("精确钉"), "{error}");
        // dev-dependencies 段不允许存在。
        let error = require_wire_manifest_hygiene(
            "[package]\nname = \"w\"\nautobins = false\nautotests = false\nautoexamples = false\nautobenches = false\n\n[lib]\npath = \"src/lib.rs\"\n\n[dependencies]\nflatbuffers = { version = \"=25.12.19\", default-features = false, features = [\"std\"] }\n\n[dev-dependencies]\ntempfile = \"3\"\n",
            root,
            "w/Cargo.toml",
        )
        .unwrap_err();
        assert!(error.contains("dev-dependencies"), "{error}");
        // build-dependencies 段不允许存在。
        let error = require_wire_manifest_hygiene(
            "[package]\nname = \"w\"\nautobins = false\nautotests = false\nautoexamples = false\nautobenches = false\n\n[lib]\npath = \"src/lib.rs\"\n\n[dependencies]\nflatbuffers = { version = \"=25.12.19\", default-features = false, features = [\"std\"] }\n\n[build-dependencies]\ncc = \"1\"\n",
            root,
            "w/Cargo.toml",
        )
        .unwrap_err();
        assert!(error.contains("build-dependencies"), "{error}");
    }

    #[test]
    fn mmap_manifest_hygiene_accepts_checked_in_manifest() {
        let repository_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("xtask 必须有父目录（仓库根）");
        check_mmap_manifest_hygiene(repository_root).unwrap();
    }

    #[test]
    fn mmap_manifest_hygiene_rejects_dependency_and_target_drift() {
        let root = std::env::temp_dir().join(format!(
            "laneflow-wire-audit-mmap-hygiene-{}",
            std::process::id()
        ));
        let package_root = root.join("crates/laneflow-format-mmap");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&package_root).unwrap();
        let write_manifest = |body: &str| {
            fs::write(package_root.join("Cargo.toml"), body).unwrap();
        };
        // auto* 键缺失（默认开启自动发现）即拒绝。
        write_manifest(
            "[package]\nname = \"m\"\n\n[lib]\npath = \"src/lib.rs\"\n\n[dependencies]\nmemmap2 = { version = \"=0.9.12\", default-features = false }\ntempfile = \"=3.27.0\"\n",
        );
        let error = check_mmap_manifest_hygiene(&root).unwrap_err();
        assert!(error.contains("autobins"), "{error}");
        // 依赖表多一条。
        write_manifest(
            "[package]\nname = \"m\"\nautobins = false\nautotests = false\nautoexamples = false\nautobenches = false\n\n[lib]\npath = \"src/lib.rs\"\n\n[dependencies]\nmemmap2 = { version = \"=0.9.12\", default-features = false }\ntempfile = \"=3.27.0\"\nserde = \"1\"\n",
        );
        let error = check_mmap_manifest_hygiene(&root).unwrap_err();
        assert!(error.contains("恰好 memmap2/tempfile 两条"), "{error}");
        // memmap2 未精确钉版。
        write_manifest(
            "[package]\nname = \"m\"\nautobins = false\nautotests = false\nautoexamples = false\nautobenches = false\n\n[lib]\npath = \"src/lib.rs\"\n\n[dependencies]\nmemmap2 = { version = \"0.9.12\", default-features = false }\ntempfile = \"=3.27.0\"\n",
        );
        let error = check_mmap_manifest_hygiene(&root).unwrap_err();
        assert!(error.contains("memmap2"), "{error}");
        // 额外 target 段。
        write_manifest(
            "[package]\nname = \"m\"\nautobins = false\nautotests = false\nautoexamples = false\nautobenches = false\n\n[lib]\npath = \"src/lib.rs\"\n\n[dependencies]\nmemmap2 = { version = \"=0.9.12\", default-features = false }\ntempfile = \"=3.27.0\"\n\n[[bin]]\nname = \"x\"\n",
        );
        let error = check_mmap_manifest_hygiene(&root).unwrap_err();
        assert!(error.contains("只许 [lib] 一个编译入口"), "{error}");
        // [target] 条件依赖段逃逸顶层依赖表钉版。
        write_manifest(
            "[package]\nname = \"m\"\nautobins = false\nautotests = false\nautoexamples = false\nautobenches = false\n\n[lib]\npath = \"src/lib.rs\"\n\n[dependencies]\nmemmap2 = { version = \"=0.9.12\", default-features = false }\ntempfile = \"=3.27.0\"\n\n[target.'cfg(unix)'.dependencies]\nshim = { path = \"shim\" }\n",
        );
        let error = check_mmap_manifest_hygiene(&root).unwrap_err();
        assert!(error.contains("[target]"), "{error}");
        // build.rs 存在。
        write_manifest(
            "[package]\nname = \"m\"\nautobins = false\nautotests = false\nautoexamples = false\nautobenches = false\n\n[lib]\npath = \"src/lib.rs\"\n\n[dependencies]\nmemmap2 = { version = \"=0.9.12\", default-features = false }\ntempfile = \"=3.27.0\"\n",
        );
        fs::write(package_root.join("build.rs"), "fn main() {}\n").unwrap();
        let error = check_mmap_manifest_hygiene(&root).unwrap_err();
        assert!(error.contains("build.rs"), "{error}");
        fs::remove_file(package_root.join("build.rs")).unwrap();
        // 自动发现目录存在即拒绝（即使 auto* 键已关闭，纵深防御）。
        fs::create_dir_all(package_root.join("examples")).unwrap();
        let error = check_mmap_manifest_hygiene(&root).unwrap_err();
        assert!(error.contains("examples"), "{error}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn forbid_textual_boundary_catches_cfg_gated_unsafe() {
        let root = std::env::temp_dir().join(format!(
            "laneflow-wire-audit-textual-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src")).unwrap();
        // cfg 门控不改变文本：平台分支里的 unsafe 必须被文本扫描抓到。
        fs::write(
            root.join("src/lib.rs"),
            "#[cfg(windows)]\nmod win { unsafe fn platform() {} }\n",
        )
        .unwrap();
        let members = vec![MemberPackage {
            name: "demo".to_string(),
            manifest_path: root.join("Cargo.toml"),
            targets: Vec::new(),
            has_build_script: false,
        }];
        let classified = vec![("demo".to_string(), UnsafeLevel::Forbid)];
        let error = check_forbid_textual_boundary(&members, &classified).unwrap_err();
        assert!(error.contains("unsafe token"), "{error}");
        // 字面量与注释里的 unsafe 字样不误报。
        fs::write(
            root.join("src/lib.rs"),
            "fn f() { assert!(\"unsafe\".len() == 6); } // unsafe naming\n",
        )
        .unwrap();
        check_forbid_textual_boundary(&members, &classified).unwrap();
        // allow 级成员不参与文本扫描（wire/mmap 由各自的边界检查覆盖）。
        let classified_allow = vec![("demo".to_string(), UnsafeLevel::Allow)];
        fs::write(root.join("src/lib.rs"), "unsafe fn allowed_here() {}\n").unwrap();
        check_forbid_textual_boundary(&members, &classified_allow).unwrap();
        // build 脚本禁令：metadata custom-build target 与 package 根 build.rs
        // 文件双通道（build.rs 可生成文本扫描不可见的 Rust 源码）。
        let members_with_build = vec![MemberPackage {
            name: "demo".to_string(),
            manifest_path: root.join("Cargo.toml"),
            targets: Vec::new(),
            has_build_script: true,
        }];
        let error = check_forbid_textual_boundary(&members_with_build, &classified).unwrap_err();
        assert!(error.contains("build 脚本"), "{error}");
        fs::write(root.join("build.rs"), "fn main() {}\n").unwrap();
        let error = check_forbid_textual_boundary(&members, &classified).unwrap_err();
        assert!(error.contains("build.rs"), "{error}");
        fs::remove_file(root.join("build.rs")).unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn forbid_textual_boundary_covers_include_global_asm_and_safe_callbacks() {
        let root = std::env::temp_dir().join(format!(
            "laneflow-wire-audit-source-loading-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("src")).unwrap();
        let members = vec![MemberPackage {
            name: "demo".to_string(),
            manifest_path: root.join("Cargo.toml"),
            targets: Vec::new(),
            has_build_script: false,
        }];
        let classified = vec![("demo".to_string(), UnsafeLevel::Forbid)];
        // include! 宏可挂接文本扫描面之外的源码，forbid 成员全面禁止
        // （include_str!/include_bytes! 只加载数据，豁免）。
        fs::write(root.join("src/lib.rs"), "include!(\"payload.rs\");\n").unwrap();
        let error = check_forbid_textual_boundary(&members, &classified).unwrap_err();
        assert!(error.contains("裸 `include` 标识符"), "{error}");
        fs::write(
            root.join("src/lib.rs"),
            "const DATA: &[u8] = include_bytes!(\"data.bin\");\n",
        )
        .unwrap();
        check_forbid_textual_boundary(&members, &classified).unwrap();
        // path 属性目标越界（.. 逃逸包根）fail closed。
        fs::write(
            root.join("src/lib.rs"),
            "#[path = \"../sibling.rs\"]\nmod sibling;\n",
        )
        .unwrap();
        let error = check_forbid_textual_boundary(&members, &classified).unwrap_err();
        assert!(error.contains("path 属性目标"), "{error}");
        // 包内相对 .rs 挂接是合法用法（tests 指向包内 support 文件），放行。
        fs::write(
            root.join("src/lib.rs"),
            "#[path = \"support/evidence.rs\"]\nmod evidence;\n",
        )
        .unwrap();
        check_forbid_textual_boundary(&members, &classified).unwrap();
        // 注释与字面量里的字样不误报。
        fs::write(
            root.join("src/lib.rs"),
            "// include!(\"payload.rs\")\nconst FIXTURE: &str = \"#[path = \\\"../x.rs\\\"]\";\n",
        )
        .unwrap();
        check_forbid_textual_boundary(&members, &classified).unwrap();
        // 正常安全回调（`$m!` 转写，ident 与 path 片段）放行：危险标识符按
        // 裸名检查，调用名间接化本身不再禁止。固件与可独立编译的安全示例
        // 同构（call!(stringify)）。
        fs::write(
            root.join("src/lib.rs"),
            "macro_rules! call { ($m:ident) => { $m!(hello) } }\npub const TEXT: &str = call!(stringify);\nmacro_rules! call_path { ($m:path) => { $m!(hello) } }\npub const PATH_TEXT: &str = call_path!(stringify);\n",
        )
        .unwrap();
        check_forbid_textual_boundary(&members, &classified).unwrap();
        // 同类回调本地传入 include：调用点字面出现该标识符，仍由裸
        // include 分支拒绝（此前该形态由 `$m!` 分支拒绝，禁令删除后边界
        // 落到裸标识符检查上）。
        fs::write(
            root.join("src/lib.rs"),
            "macro_rules! call { ($m:ident, $p:literal) => { $m!($p) } }\ncall!(include, \"payload.rs\");\n",
        )
        .unwrap();
        let error = check_forbid_textual_boundary(&members, &classified).unwrap_err();
        assert!(error.contains("裸 `include` 标识符"), "{error}");
        // 裸 `global_asm` 标识符禁绝：`global_asm!` 无需 unsafe 块，非活动
        // cfg 分支不进当前编译单元、单平台 hermetic 编译抓不住，只能由文本
        // 层拒绝。限定路径形态（直接调用同构，不单列）。
        fs::write(
            root.join("src/lib.rs"),
            "#[cfg(windows)]\ncore::arch::global_asm!(\"\");\n",
        )
        .unwrap();
        let error = check_forbid_textual_boundary(&members, &classified).unwrap_err();
        assert!(error.contains("裸 `global_asm` 标识符"), "{error}");
        // 别名导入形态。
        fs::write(
            root.join("src/lib.rs"),
            "#[cfg(windows)]\nuse core::arch::global_asm;\n",
        )
        .unwrap();
        let error = check_forbid_textual_boundary(&members, &classified).unwrap_err();
        assert!(error.contains("裸 `global_asm` 标识符"), "{error}");
        // 本地回调传参形态：调用点字面出现该标识符。
        fs::write(
            root.join("src/lib.rs"),
            "macro_rules! call { ($m:ident, $p:literal) => { #[cfg(windows)] $m!($p); } }\ncall!(global_asm, \"\");\n",
        )
        .unwrap();
        let error = check_forbid_textual_boundary(&members, &classified).unwrap_err();
        assert!(error.contains("裸 `global_asm` 标识符"), "{error}");
        // 注释与字符串字面量里的字样放行；更长标识符的粘连不匹配。
        fs::write(
            root.join("src/lib.rs"),
            "// global_asm!(\"evil\")\nconst NOTE: &str = \"global_asm\";\nfn my_global_asm_stub() {}\n",
        )
        .unwrap();
        check_forbid_textual_boundary(&members, &classified).unwrap();
        // 标点元变量拼装（`$b:tt` 承接 `!`），但宏体内的裸 `include`
        // 标识符必然以字面出现：被裸标识符禁令捕获。
        fs::write(
            root.join("src/lib.rs"),
            "macro_rules! load { ($b:tt, $p:literal) => { include $b ($p) } }\nload!(!, \"payload.txt\");\n",
        )
        .unwrap();
        let error = check_forbid_textual_boundary(&members, &classified).unwrap_err();
        assert!(error.contains("裸 `include` 标识符"), "{error}");
        // 调用点传参形态：宏体是纯元变量碎片 `$m $b ($p)`，`include` 标识符
        // 在调用点字面出现，同样被裸标识符禁令捕获。
        fs::write(
            root.join("src/lib.rs"),
            "macro_rules! load { ($m:ident, $b:tt, $p:literal) => { $m $b ($p) } }\nload!(include, !, \"payload.txt\");\n",
        )
        .unwrap();
        let error = check_forbid_textual_boundary(&members, &classified).unwrap_err();
        assert!(error.contains("裸 `include` 标识符"), "{error}");
        // 普通宏定义（$crate、$x:expr、重复结构）是合法用法：放行。
        fs::write(
            root.join("src/lib.rs"),
            "macro_rules! double { ($x:expr) => { $x + $x } }\nmacro_rules! reexport { () => { $crate::helper!() } }\nfn f() { double!(1); }\n",
        )
        .unwrap();
        check_forbid_textual_boundary(&members, &classified).unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn classify_member_lints_covers_two_classes_and_fail_closed() {
        assert_eq!(
            classify_member_lints("[lints]\nworkspace = true\n", "a").unwrap(),
            UnsafeLevel::Forbid
        );
        assert_eq!(
            classify_member_lints("[lints.rust]\nunsafe_code = \"allow\"\n", "a").unwrap(),
            UnsafeLevel::Allow
        );
        // deny 不再是可登记形态：中间档已随 mmap 例外独立成 crate 删除。
        let error =
            classify_member_lints("[lints.rust]\nunsafe_code = \"deny\"\n", "a").unwrap_err();
        assert!(error.contains("fail closed"), "{error}");
        let error = classify_member_lints("[dependencies]\n", "a").unwrap_err();
        assert!(error.contains("没有 [lints] 段"), "{error}");
        let error =
            classify_member_lints("[lints.rust]\nunsafe_code = \"warn\"\n", "a").unwrap_err();
        assert!(error.contains("fail closed"), "{error}");
        let error = classify_member_lints("[lints\n", "a").unwrap_err();
        assert!(error.contains("TOML 解析失败"), "{error}");
    }

    #[test]
    fn expected_classification_matches_registered_sets() {
        let classified: Vec<(String, UnsafeLevel)> = vec![
            ("laneflow-runtime".to_string(), UnsafeLevel::Forbid),
            ("laneflow-format".to_string(), UnsafeLevel::Forbid),
            (AUDITED_MMAP_PACKAGE_NAME.to_string(), UnsafeLevel::Allow),
            (
                schema_codegen::AUDITED_MOTION_PACKAGE_NAME.to_string(),
                UnsafeLevel::Allow,
            ),
            (
                schema_codegen::AUDITED_PROBE_PACKAGE_NAME.to_string(),
                UnsafeLevel::Allow,
            ),
            (
                schema_codegen::ROAD_EDITING.wire_package_name.to_string(),
                UnsafeLevel::Allow,
            ),
            (
                schema_codegen::RUNTIME_SNAPSHOT
                    .wire_package_name
                    .to_string(),
                UnsafeLevel::Allow,
            ),
        ];
        require_expected_classification(&classified).unwrap();

        let mut extra_allow = classified.clone();
        extra_allow.push(("evil".to_string(), UnsafeLevel::Allow));
        let error = require_expected_classification(&extra_allow).unwrap_err();
        assert!(error.contains("allow"), "{error}");

        let missing_allow: Vec<(String, UnsafeLevel)> = classified
            .iter()
            .filter(|(_, level)| *level != UnsafeLevel::Allow)
            .cloned()
            .collect();
        assert!(require_expected_classification(&missing_allow).is_err());
    }

    #[test]
    fn parse_workspace_members_maps_kinds_and_records_custom_build() {
        let metadata = serde_json::json!({
            "packages": [{
                "name": "demo",
                "manifest_path": "/repo/crates/demo/Cargo.toml",
                "targets": [
                    { "name": "demo", "kind": ["lib"], "src_path": "/repo/crates/demo/src/lib.rs" },
                    { "name": "integration", "kind": ["test"], "src_path": "/repo/crates/demo/tests/integration.rs" },
                    { "name": "tool", "kind": ["bin"], "src_path": "/repo/crates/demo/src/bin/tool.rs" },
                    { "name": "bench1", "kind": ["bench"], "src_path": "/repo/crates/demo/benches/bench1.rs" },
                    { "name": "ex", "kind": ["example"], "required-features": ["native-example"], "src_path": "/repo/crates/demo/examples/ex.rs" },
                    { "name": "build-script", "kind": ["custom-build"], "src_path": "/repo/crates/demo/build.rs" }
                ]
            }]
        });
        let members = parse_workspace_members(&metadata).unwrap();
        assert_eq!(members.len(), 1);
        assert_eq!(members[0].name, "demo");
        assert_eq!(
            members[0].manifest_path,
            PathBuf::from("/repo/crates/demo/Cargo.toml")
        );
        assert!(members[0].has_build_script);
        assert_eq!(
            members[0].targets,
            vec![
                TargetInvocation {
                    flag: "--lib",
                    name: None,
                    label: "lib".to_string(),
                    required_features: Vec::new()
                },
                TargetInvocation {
                    flag: "--test",
                    name: Some("integration".to_string()),
                    label: "test `integration`".to_string(),
                    required_features: Vec::new()
                },
                TargetInvocation {
                    flag: "--bin",
                    name: Some("tool".to_string()),
                    label: "bin `tool`".to_string(),
                    required_features: Vec::new()
                },
                TargetInvocation {
                    flag: "--bench",
                    name: Some("bench1".to_string()),
                    label: "bench `bench1`".to_string(),
                    required_features: Vec::new()
                },
                TargetInvocation {
                    flag: "--example",
                    name: Some("ex".to_string()),
                    label: "example `ex`".to_string(),
                    required_features: vec!["native-example".to_string()]
                },
            ]
        );
    }

    #[test]
    fn parse_workspace_members_fails_closed_on_unknown_kind_and_empty() {
        let unknown = serde_json::json!({
            "packages": [{
                "name": "demo",
                "manifest_path": "/repo/crates/demo/Cargo.toml",
                "targets": [{ "name": "mystery", "kind": ["cdylib"], "src_path": "/repo/crates/demo/src/lib.rs" }]
            }]
        });
        let error = parse_workspace_members(&unknown).unwrap_err();
        assert!(error.contains("未知"), "{error}");

        let empty = serde_json::json!({ "packages": [] });
        let error = parse_workspace_members(&empty).unwrap_err();
        assert!(error.contains("不含任何 package"), "{error}");

        let proc_macro = serde_json::json!({
            "packages": [{
                "name": "demo",
                "manifest_path": "/repo/crates/demo/Cargo.toml",
                "targets": [{ "name": "demo", "kind": ["proc-macro"], "src_path": "/repo/crates/demo/src/lib.rs" }]
            }]
        });
        // proc-macro 在宏展开期任意构造 token，文本扫描与单平台 check 编译
        // 都无法覆盖这种逃逸：fail closed。
        let error = parse_workspace_members(&proc_macro).unwrap_err();
        assert!(error.contains("proc-macro"), "{error}");
    }

    #[test]
    fn parse_workspace_members_rejects_non_rs_target_source() {
        // `[lib] path = "src/lib.txt"` 形态：非 .rs 源逃逸 forbid 文本扫描。
        let non_rs = serde_json::json!({
            "packages": [{
                "name": "demo",
                "manifest_path": "/repo/crates/demo/Cargo.toml",
                "targets": [{ "name": "demo", "kind": ["lib"], "src_path": "/repo/crates/demo/src/lib.txt" }]
            }]
        });
        let error = parse_workspace_members(&non_rs).unwrap_err();
        assert!(error.contains(".rs 扩展名"), "{error}");

        let no_extension = serde_json::json!({
            "packages": [{
                "name": "demo",
                "manifest_path": "/repo/crates/demo/Cargo.toml",
                "targets": [{ "name": "demo", "kind": ["lib"], "src_path": "/repo/crates/demo/src/lib" }]
            }]
        });
        let error = parse_workspace_members(&no_extension).unwrap_err();
        assert!(error.contains(".rs 扩展名"), "{error}");

        let missing_src_path = serde_json::json!({
            "packages": [{
                "name": "demo",
                "manifest_path": "/repo/crates/demo/Cargo.toml",
                "targets": [{ "name": "demo", "kind": ["lib"] }]
            }]
        });
        let error = parse_workspace_members(&missing_src_path).unwrap_err();
        assert!(error.contains("src_path"), "{error}");
    }

    #[test]
    fn parse_workspace_members_rejects_src_path_outside_package() {
        // `[lib] path = "../../payload.rs"` 形态：扩展名合法但源文件逃逸
        // package 目录，forbid 文本扫描面（只覆盖 package 目录树）够不到。
        let escaping = serde_json::json!({
            "packages": [{
                "name": "demo",
                "manifest_path": "/repo/crates/demo/Cargo.toml",
                "targets": [{ "name": "demo", "kind": ["lib"], "src_path": "/repo/payload.rs" }]
            }]
        });
        let error = parse_workspace_members(&escaping).unwrap_err();
        assert!(error.contains("逃逸 package 目录"), "{error}");

        // `..` 相对逃逸经词法归一化后同样拒绝。
        let dotdot = serde_json::json!({
            "packages": [{
                "name": "demo",
                "manifest_path": "/repo/crates/demo/Cargo.toml",
                "targets": [{ "name": "demo", "kind": ["lib"], "src_path": "/repo/crates/demo/../payload.rs" }]
            }]
        });
        let error = parse_workspace_members(&dotdot).unwrap_err();
        assert!(error.contains("逃逸 package 目录"), "{error}");
    }

    #[test]
    fn forbid_path_dependencies_must_target_workspace_members() {
        let root = std::env::temp_dir().join(format!(
            "laneflow-wire-audit-path-deps-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("crates/a")).unwrap();
        fs::create_dir_all(root.join("crates/b")).unwrap();
        fs::create_dir_all(root.join("outside")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\"]\n",
        )
        .unwrap();
        let members = vec![
            MemberPackage {
                name: "a".to_string(),
                manifest_path: root.join("crates/a/Cargo.toml"),
                targets: Vec::new(),
                has_build_script: false,
            },
            MemberPackage {
                name: "b".to_string(),
                manifest_path: root.join("crates/b/Cargo.toml"),
                targets: Vec::new(),
                has_build_script: false,
            },
        ];
        let classified = vec![
            ("a".to_string(), UnsafeLevel::Forbid),
            ("b".to_string(), UnsafeLevel::Forbid),
        ];
        // 成员间 path 依赖 + 字符串版版本依赖：合法，放行。
        fs::write(
            root.join("crates/a/Cargo.toml"),
            "[dependencies]\nb = { path = \"../b\" }\nserde = \"1\"\n",
        )
        .unwrap();
        fs::write(root.join("crates/b/Cargo.toml"), "[dependencies]\n").unwrap();
        check_forbid_path_dependencies(&members, &classified, &root).unwrap();
        // path 依赖指向 workspace 外目录（如 exclude 的 fuzz/ 树）：拒绝。
        fs::write(
            root.join("crates/a/Cargo.toml"),
            "[dependencies]\nevil = { path = \"../../outside\" }\n",
        )
        .unwrap();
        let error = check_forbid_path_dependencies(&members, &classified, &root).unwrap_err();
        assert!(error.contains("非 workspace 成员"), "{error}");
        // 根 manifest [workspace.dependencies] 的 path 同样受限。
        fs::write(
            root.join("crates/a/Cargo.toml"),
            "[dependencies]\nb = { path = \"../b\" }\n",
        )
        .unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\"]\n\n[workspace.dependencies]\nevil = { path = \"outside\" }\n",
        )
        .unwrap();
        let error = check_forbid_path_dependencies(&members, &classified, &root).unwrap_err();
        assert!(error.contains("非 workspace 成员"), "{error}");
        // [target.'cfg()'] 条件段内的 path 依赖同样受限。
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\"]\n",
        )
        .unwrap();
        fs::write(
            root.join("crates/a/Cargo.toml"),
            "[target.'cfg(unix)'.dependencies]\nevil = { path = \"../../outside\" }\n",
        )
        .unwrap();
        let error = check_forbid_path_dependencies(&members, &classified, &root).unwrap_err();
        assert!(error.contains("非 workspace 成员"), "{error}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn canary_source_contains_unsafe_usage() {
        assert!(CANARY_LIB_RS.contains("unsafe"));
    }

    #[test]
    fn tail_truncate_respects_char_boundary() {
        // 切口正落在三字节字符 `界`（字节 101..104）中间：旧实现按字节切片
        // 会 panic，新实现必须推进到 char 边界并把半个字符整体排除。
        let mut text = "x".repeat(101);
        text.push('界');
        text.push_str(&"y".repeat(3998));
        let tail = tail_truncate(&text);
        let prefix = "…（截断）\n";
        assert!(tail.starts_with(prefix), "{tail}");
        assert_eq!(&tail[prefix.len()..], &"y".repeat(3998), "{tail}");

        assert_eq!(tail_truncate("abc"), "abc");
    }

    #[test]
    fn wire_lib_rs_pins_match_checked_in_files() {
        let repository_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("xtask 必须有父目录（仓库根）");
        check_wire_lib_rs_pins(repository_root).unwrap();
    }

    #[test]
    fn generated_rs_pins_match_checked_in_files() {
        let repository_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("xtask 必须有父目录（仓库根）");
        check_generated_rs_pins(repository_root).unwrap();
    }
}
