+++
schema_version = 1
id = "design-compiler-foundation"
kind = "design"
status = "accepted"
revised_date = "2027-01-02"
summary = "定义编译器中间表示、前端接入与编译基础合同。"
scope = "laneflow-static-contract、laneflow-compiler、有类型抽象语法树（Typed Abstract Syntax Tree， Typed AST）→高层中间表示（High-level Intermediate Representation，HIR）→中层 中间表示（Mid-level Intermediate Representation，MIR）→已验证规范低层中间表示 （Validated Canonical Low-level Intermediate Representation，Canonical LIR）、 合成领域专用语言前端（Synthetic Domain-specific Language Frontend，Synthetic DSL Frontend）、标识 v1（Identity v1）首次实现、确定性（Determinism）编译、诊断 （Diagnostic）与正本来源投影"
applicability = "#applicability"
related = ["adr-0014", "adr-0020", "adr-0021", "adr-0023", "adr-0025", "adr-0035", "design-core-runtime-performance-baseline", "design-network-compiler", "design-numeric-representation", "design-road-editing-source-and-geometry-frontend", "design-spatial-geometry", "reference-glossary"]
+++

# 编译器基础设施与合成领域专用语言前端

<a id="applicability"></a>
## 适用边界与依据

编译器以有类型来源模块为入口，经 Typed AST → HIR → MIR → Canonical LIR 原子产出
受检规范制品与来源伴随数据。路线生命周期由 `TrafficWorld::register_route` 拥有。

关联决策与设计：

- `../adr/0014-residual-aware-f32-core-authority-and-migration-gates.md`
- `../adr/0020-compiler-owned-static-network-and-static-image.md`
- `../adr/0021-traffic-infrastructure-and-host-boundary.md`
- `../adr/0023-road-editing-state-and-phased-network-replacement.md`
- `../adr/0025-checked-canonical-network-and-shared-static-network.md`
- `../adr/0035-compile-limits-and-resource-ledger.md`
- `network-compiler.md`
- `road-editing-source-and-geometry-frontend.md`
- `numeric-representation.md`
- `spatial-geometry.md`
- `core-runtime-performance-baseline.md`（复用 P100 硬件身份，不复用运行时规模或预算）
- #308 校准证据与首轮生产基线原件见[固定提交][retired-baselines-tree]（#1382 退役）
- [G4 工作负载清单][calibration-workloads]
- [G4 R0 报告][calibration-report]
- [G4 R0 Evidence][calibration-evidence]
- [G4 R0 raw][calibration-raw]
- `../reference/glossary.md`

## 术语规范

本文的以中文术语和中文定义为准，英文只作辅助理解。完整双语映射以
`../reference/glossary.md` 为唯一事实来源（Single Source of Truth，SSOT）。Rust
类型、包（crate）、字段、版本值、诊断代码和协议常量等精确标识符使用反引号保留
原文。

本文严格区分当前态（Current State）与目标态（Target State）。下文首次出现的领域
术语给出英文辅助名，后续只使用中文规范名或 glossary 登记的精确缩写，不在本文另立
竞争定义。

## 1. 设计状态与目标

本文把已接受（Accepted）的架构决策记录（Architecture Decision Record，ADR）0020
与 `network-compiler.md` 的长期封闭契约（Closed Contract）落实为现行编译器基础。
本文不重新讨论下列已接受结论：

- 编译器是全部静态路网语义的唯一编译裁决方；
- 不存在 L1/L2，也不以运行时对象图或 Spatial 登记表作为编译器中间表示；
- 所有正式前端是正本来源模块图（Authoritative Source Module Graph）中的平级来源
  模块（Source Module）；
- 只有以已验证规范低层中间表示为静态语义核心的成功编译结果可以进入编译发射器
  （Compiler Emitter）；
- 稳定声明 / 可独立寻址派生实体使用稳定标识（Stable Identifier），所有者局部关系
  （Owner-local Relation）/ 所有者局部出现记录（Owner-local Occurrence）和低层表行
  使用各自不同的引用形式；
- 干净单工作线程编译（Clean Single-thread Compile）是并行或增量实现的确定性
  预言机：内存 LIR 必须具有相同规范语义，后继制品发射器存在时则必须产生相同精确
  字节；
现行编译器基础负责：

1. 建立可以继续承载官方几何文档前端、导入前端与编辑器编制界面的真实编译器基础；
2. 用合成领域专用语言前端完成首个可执行全管线；
3. 首次实现并冻结标识 v1 的字节、已知向量（Known Vector）和失败关闭（Fail
   Closed）语义；
4. 以发射、后发射检查和共享静态路网构建证明 Canonical LIR 到当前运行时输入的闭合；
5. 建立编译时延、峰值 / 保留内存（Retained Memory）和规模扩展基线，不以运行时
   交通参与单元规模替代编译器工作量。

## 2. 包与依赖拆分

### 2.1 当前包边界

```text
laneflow-compiler -------------> laneflow-static-contract
laneflow-compiler -------------> laneflow-format
```

实线箭头表示左侧的正常库依赖右侧，虚线只表示测试开发依赖；正常库依赖形成包依赖图
（Crate Dependency Graph，crate DAG）。

中文术语与英文辅助名统一见 `../reference/glossary.md`；下表不重复定义双语映射。

| 包                         | 拥有职责                                                                                         | 禁止职责 / 依赖                                           |
| -------------------------- | ------------------------------------------------------------------------------------------------ | --------------------------------------------------------- |
| `laneflow-static-contract` | `StableId128`、实体种类 / 字段标签登记、标识版本、有类型逻辑序号、值级公共常量和规范几何长度函数 | `Serde`、文件系统、编译遍、运行时、空间层、编译器标识实现 |
| `laneflow-compiler`        | 正本来源模块图、中间表示、官方前端、编译遍、诊断、标识实现、制品发射与发布前编排                 | 运行时 / 空间层对象图、文件安装策略、持久化运行时内存布局 |

`laneflow-static-contract` 使用 `#![no_std]`，只保存跨编译器、格式、镜像与运行时的
小型值类型和机器可读登记常量。它不提供完整标识编码函数；标识生成仍由 compiler
实现，#299 在 `laneflow-format` 中增加的后发射检查也不重新实现 StableId 编码、
BLAKE3 派生或碰撞登记。

共享有类型逻辑序号的封闭标记类型（sealed marker）、`Ordinal<K>` 与稳定实体种类
标记类型（kind marker）也由 `laneflow-static-contract` 拥有；有类型抽象语法树、
HIR 和 MIR 的区块分配键（arena key）则留在编译器内部。这样后继
`laneflow-format`、`laneflow-static-network` 和 `laneflow-runtime` 可以共享零成本
类型，而编译器临时表不会被误写成长期公共契约。

### 2.2 下游职责

- `laneflow-format` 拥有公共可移植规范制品、后发射检查与 LFCP 2；
- `laneflow-static-network` 拥有受检 LFCA 构建闭合、performance-first layout 与共享生命周期；
- `laneflow-runtime` 与空间层消费同一 `SharedNetworkRevision`；
- 路网修订切换与运行时快照由各自 Runtime 合同负责。

编译器只公开后继发射器所需的只读 Canonical LIR 视图，不以私有临时线格式建立第二套
公共字节契约。

### 2.3 #315 官方前端共同接入、#296 道路编辑与 #297 调整后边界

#315 建立的共同受检模块接入继续服务 Synthetic、道路编辑和后续正式编制前端。

```text
laneflow-compiler ----------------> laneflow-static-contract / laneflow-format
laneflow-compiler -X-------------> runtime / spatial
```

编译器不依赖 Runtime 或 Spatial。测试与生产接入使用编译器原生有类型模块。

道路编辑 FlatBuffers 合同选择字段私有、借用完整 size-prefixed FlatBuffers bytes 的
`RoadEditingModuleInput`，并由唯一原子
`CompilationUnitBuilder::add_road_editing_module` 在同一次 builder 可变借用中取得
剩余预算、执行有界 verifier、语义预检、降阶和共同接入。它不公开预构造
`GeometryModule`、wire DTO、通用模块特征或第二条接入路径。

道路编辑来源的 owner tree 必须在单模块内闭合：模块级 key 按 kind 唯一，
owner-scoped key 只在直接 parent 下唯一，来源地址和 writer 顺序携带完整 owner-key
tuple。第一方 Rust 接口同时提供字段私有有类型来源构造面和 writer；writer 只生成
标准 owned bytes，编译器仍把 reader/verifier 作为不受信任字节的唯一准入边界。
当前 fixture 使用编译器原生有类型来源。

## 3. 公共接口与构造规范

### 3.1 生产公共面

`laneflow-compiler` 的生产公共面限制为四类能力：官方来源构造、编译执行、
诊断与资源限制、只读已验证输出。它只公开合成领域专用语言前端的来源构造接口，
不公开通用前端插件接口。以下第一段代码列出现行受检构造面：

```rust
pub struct SourceModuleHeader { /* 调用方提供的非内容字段，私有字段 */ }
pub struct SourceModuleDescriptor { /* 私有字段 */ }
pub struct SyntheticModuleBuilder { /* 私有字段 */ }
pub struct SyntheticModule { /* 私有字段 */ }
pub struct CompilationUnitBuilder { /* 私有字段 */ }
pub struct CompilationUnit { /* 私有字段 */ }
pub struct ValidatedCanonicalLir { /* 私有字段 */ }
pub struct ValidatedSourceMapInput { /* 私有字段 */ }
pub struct CompilationMetrics { /* 私有字段 */ }
pub struct CompilationOutput { /* 私有字段 */ }
pub struct CompileProfile { /* 私有字段 */ }
pub struct DiagnosticBundle { /* 私有字段 */ }

impl CompileProfile {
    pub fn single_network_10k_stable_entities() -> Self;
}

impl SyntheticModuleBuilder {
    pub fn new(
        header: SourceModuleHeader,
        limits: &CompileProfile,
    ) -> Result<Self, DiagnosticBundle>;

    pub fn finish(self) -> Result<SyntheticModule, DiagnosticBundle>;
}

impl CompilationUnitBuilder {
    pub fn new(limits: CompileProfile) -> Self;

    pub fn add_synthetic_module(
        &mut self,
        module: SyntheticModule,
    ) -> Result<&mut Self, DiagnosticBundle>;

    pub fn build(self) -> Result<CompilationUnit, DiagnosticBundle>;
}

pub struct Compiler { /* 可复用暂存区和不可变配置 */ }

impl Compiler {
    pub fn new() -> Self;

    pub fn retained_capacity_bytes(&self) -> u64;

    pub fn compile(
        &mut self,
        unit: CompilationUnit,
    ) -> Result<CompilationOutput, DiagnosticBundle>;
}

impl CompilationOutput {
    pub fn metrics(&self) -> CompilationMetrics;
    pub fn compile_profile_id(&self) -> &'static str;
}
```

以上代码表达现行公共接口形状。实现可以在不改变公共构造、所有权、可见性、错误和确定性
契约的前提下细化包内私有字段与实现名称；任何公共接口或上述契约变化都必须重新进入设计，
不得作为实现细节直接修改。

以下第二段代码登记多文档共同能力；它不包含 JSON 专用入口：

```rust
pub struct SourceDocumentOrigin { /* 字段私有的逐文档显示/审计来源 */ }
pub struct SourceDocumentDescriptor { /* 私有字段 */ }

impl CompileProfile {
    pub fn single_network_1m_stable_entities() -> Self;
}
```

共同接入包含下列变化：`SourceModuleDescriptor` 保留为只读公共逻辑模块值，
新增版本化文档集摘要查询；文档专属的键、摘要、长度和来源记录由只读公共
`SourceDocumentDescriptor` / `SourceDocumentOrigin` 暴露。二者不提供公开构造器；
`ValidatedSourceMapInput` 分别提供稳定顺序的模块与文档视图。

`SyntheticModuleBuilder` 只接受首批支持矩阵中的领域构造；
`CompilationUnitBuilder` 只通过具体且封闭的官方前端入口接收完成受检构造的来源模块。
必须保持：

- `TypedAstSink`、`TypedAstModule` 与官方前端调度接口是包内私有实现；
- 官方前端只能经受检接收器产生 `TypedAstModule`，不能构造 HIR、MIR 或 LIR；
- `ValidatedCanonicalLir` 和 `ValidatedSourceMapInput` 字段私有，只暴露稳定只读视图；
- `CompilationOutput` 原子拥有 LIR、已验证源映射输入和非错误级诊断；
- 不公开未验证 LIR 的后端入口；编译失败不返回部分 LIR 或部分源映射；
- 编译器实例可以复用暂存区容量，但上次失败不能污染下次编译结果。

后继正式前端可以增加各自的受检 `add_*_module` 方法。
### 3.2 官方前端封闭边界

#292 与 v0.10 不承诺稳定的第三方自定义前端扩展接口。编译器可以在包内使用封闭特征
（sealed trait）或等价私有调度承载官方合成领域专用语言前端、几何文档前端与导入
前端；该边界允许一次模块级动态分派或泛型单态化，不进入记录级循环，但它不是公共
接口、稳定应用二进制接口或跨版本兼容面。官方前端必须通过包内 `TypedAstSink` 的
受检构造接口：

- 每个来源模块必须有稳定编制命名空间标识（Authoring Namespace ID）
  `authoringNamespaceId`、来源语言（Source Language）、`sourceContentDigest`、前端
  版本、选项摘要与来源链（Provenance）；
- 每个声明必须有显式稳定键和来源位置（Source Span）；
- 可发布模块不接受匿名命名空间、缺失来源链或测试专用来源位置；
- 前端专用语法（Frontend-specific Syntax）可以作为来源诊断元数据保留，但不得
  绕过共同 HIR/MIR 编译遍。

现行规则把第一项扩展为每个逻辑来源模块拥有一个或多个来源文档；每份
文档各自绑定稳定文档键、精确内容摘要、长度和逐文档来源记录。模块级来源链只描述
工具、选项和整体转换，不能替代各文档自身的显示/审计来源；
`SourceDocumentDescriptor` / `SourceDocumentOrigin` 是当前表示的一部分。

第三方工具在 v0.10 可以调用公开的合成领域专用语言构造接口；后继官方几何文档
前端、导入前端或编辑器编制界面分别通过其冻结的来源契约接入，而不是让调用方构造
编译器抽象语法树。这样避免在只有一个生产前端时提前冻结 AST 兼容面，也不把 Rust
特征（trait）误写成稳定二进制插件接口。

只有出现明确的第三方自定义语法 / 数据源需求，并且至少有两类独立前端实现能够证明
共同边界后，才另立议题和 G1 讨论公共扩展协议。届时必须重新裁决：

- 版本协商、兼容与弃用策略；
- 进程内库接口还是隔离进程、`WebAssembly` 或进程间通信（Inter-process
  Communication，IPC）协议；
- 不受信任前端的资源限制、崩溃隔离和供应链边界；
- 来源链、诊断位置、确定性与可复现性；
- 公共来源模型是否能保持独立于编译器私有的有类型抽象语法树、HIR 和 MIR。

本段只登记后继决策入口，不预选具体协议，也不构成 v0.10 兼容承诺。

### 3.3 官方前端共同受检模块接入

当前 `CompilationUnitBuilder` / `CompilationUnit` 对
`SyntheticModule` 的内部依赖替换为编译器私有（compiler-private）共同表示，同时保持
公开构造面为来源专用的具体类型。下列名称表达所有权和阶段边界；除已经接受的公开类型名以及
`TypedAstModule` / `TypedAstDeclaration` 外，实现可以选择等价的私有名称：

```rust
pub struct SyntheticModule { /* 字段私有的官方具体模块 */ }
// #296 的 production 编译输入只公开受检 expected document key + 借用 bytes；
// 公开编制 model/writer 是独立 authoring API。
pub struct RoadEditingModuleInput<'a> { /* expected key + 完整 size-prefixed bytes + 可选显示来源 */ }
// generated wire view 与 verifier 后的 Typed AST/HIR/MIR 保持 compiler-private。

struct AdmittedOfficialModule {
    typed_ast: TypedAstModule,
    resource_counts: ModuleResourceCounts,
}

pub struct SourceDocumentOrigin {
    /* 文档角色和稳定显示/审计来源；字段私有 */
}

pub struct SourceDocumentDescriptor {
    /* 文档键、内容摘要、原始字节长度、所属模块与逐文档来源记录 */
}

struct TypedAstModule {
    descriptor: SourceModuleDescriptor,
    source_documents: Box<[SourceDocumentDescriptor]>,
    imports: Box<[ImportRecord]>,
    declarations: Box<[TypedAstDeclaration]>,
}

struct TypedAstEntityAddress {
    /* owner local-key components（module-scoped 为空）+ 原始 sibling-local key */
}

struct DeclarationHeader {
    /* entity kind + TypedAstEntityAddress + 独立 identity local key + SourceLocation */
}

struct OwnedEntityReference<K> {
    /* target module namespace + TypedAstEntityAddress + SourceLocation */
}

pub struct CompilationUnitBuilder {
    modules: Vec<AdmittedOfficialModule>,
    /* 与 admitted module 对齐的来源位置 context、唯一性索引和累计资源状态 */
}

pub struct CompilationUnit {
    modules: Box<[TypedAstModule]>,
    /* 已验证的编译单元级计数 */
}
```

`SourceModuleDescriptor` 表达逻辑模块的命名空间、来源语言、工具/选项、整体转换来源链，以及版本化的 `sourceDocumentSetDigest`；精确文档键、摘要、长度和逐文档来源
保存在字段私有的 `SourceDocumentDescriptor`。一个逻辑模块必须拥有一个或多个来源
文档，多文档前端不得为每份文档虚构模块、命名空间或导入边。

`SourceDocumentOrigin` 是冷的显示/审计元数据，不是内容身份或信任锚。实现可以把重复
来源字符串驻留到共享表，并让文档描述符只保留紧凑序号；来源记录不进入文档集摘要
原像。
`sourceDocumentSetDigest` v1 是模块级快速重放/缓存比较值，不替代逐文档精确身份，也不参与实体
稳定标识。官方前端先对每份规范来源记录精确字节各计算一次 SHA-256，形成
`sourceDocumentDigest`；随后只对已经派生的文档描述符计算一次 SHA-256 聚合，不重新读取或哈希
来源全文，并复用模块内文档规范化所需的同一次排序结果，不执行第二次规范排序。聚合原像按
`sourceDocumentKey` UTF-8 字节序排列，依次编码：ASCII 域
`LFSOURCE-DOCUMENT-SET`、`u32` 小端版本 `1`、`u32` 小端文档数，以及每份文档的 `u32`
小端键字节数、键字节、`u32` 小端 `sourceRecordByteLen` 和 32 字节
`sourceDocumentDigest`。算法或编码变化必须提升文档集摘要版本并更新已知向量；不能选择“第一个
文档”充当模块摘要，也不能让单文档模块把文档摘要与文档集摘要混为同一语义。

**来源摘要的制品归类。** 按
[ADR 0033 §9][adr-0033]，下列来源追溯
摘要随可移植规范制品家族保持 SHA-256。重放、缓存比较与来源链是用途，不代表摘要
只在进程内存在；判定须追踪到实际持久化字段，不能据调用次数改选瞬态指纹或内部完整性
摘要的默认算法。

| 摘要                                                | 制品字段或派生去向                                                                                                                | 算法结论                         |
| --------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------- | -------------------------------- |
| `sourceDocumentDigest`                              | LFSM `SourceDocument` tag 4 `sourceContentDigest:Sha256`                                                                          | 保持 SHA-256                     |
| `sourceDocumentSetDigest`                           | LFSM `SourceModule` tag 4 `sourceDocumentSetDigest:Sha256`；同时进入来源集合摘要原像                                              | 保持 SHA-256                     |
| `sourceCollectionDigest`                            | LFCA `CompilerProvenance` tag 3、LFSM `SourceMapBinding` tag 8、LFCP `SourceMapBinding` tag 6，均为 `Sha256`                      | 保持 SHA-256                     |
| `compileOptionsDigest`                              | LFCA `CompilerProvenance` tag 4 `compileOptionsDigest:Sha256`；现行无选项原像的冻结常量                                           | 保持 SHA-256                     |
| `parametersAndInputsDigest`                         | LFSM `SourceModule` tag 9 `parametersAndInputsDigest:Sha256`；道路编辑来源还保存于 LFRE `Provenance.parameters_and_inputs_digest` | 保持 SHA-256                     |
| `frontendOptionsDigest`（模块描述符）               | LFSM `SourceModule` tag 7 `frontendOptionsDigest:Sha256`                                                                          | 保持 SHA-256                     |
| 道路编辑来源的 `Provenance.frontend_options_digest` | 原值保存于 LFRE；与几何近似语义版本、精度和方向档位一起派生模块描述符的 `frontendOptionsDigest`，再写入 LFSM                      | 保持 SHA-256；原值与派生值不混同 |

字段与原像以[可移植规范制品][portable-artifact] §3.7、§4.1、§6 和
[道路编辑来源登记][road-editing-schema] §4 为准。逐文档摘要与文档集
摘要直接写入 LFSM；LFCA 通过来源集合摘要绑定它们，不直接保存这两个字段。
`compileOptionsDigest` 不由来源文档聚合产生，也不是生成器编制选项摘要。

生成器按同一去向归类：走廊生成器的 `config_digest` 与编制选项摘要通过 Synthetic
模块头原值进入 LFSM tag 9/7；城市生成器的 `config_digest` 用于公共模块，包含规模及
可选容量增量的 `topology_digest` 用于拓扑模块，路口生成器的配置摘要包含适用的多路口
布局标记，它们均经道路编辑来源进入 LFSM tag 9。城市与路口生成器的原始编制选项摘要
先进入 LFRE，再经上述几何配置聚合进入 LFSM tag 7。直接道路编制的冻结参数/选项摘要
也沿用这一路径。这些值均影响持久制品，不存在可独立替换算法的进程内中间摘要。

来源语义摘要由懂得 LaneFlow 来源与格式的实现重算；不声称通用文件工具能解释其原像。
宿主资产管线和通用工具校验的是制品对象精确字节摘要。这里保持 SHA-256 的理由是
ADR 0033 §9 的同一格式家族约束，不是已测得更换算法没有性能收益，也不增加来源真实性
保证。现有 `Sha256` 字段与 `Sha256Digest` 类型继续准确描述该算法，无需改名。

共同有类型抽象语法树声明使用私有
`TypedAstDeclaration`。HIR 只遍历
`TypedAstModule` 与 `TypedAstDeclaration`，不能按 `SourceLanguage`、前端种类或公开
模块封装在记录级分支。`SourceLanguage` 连续登记为 `1=SyntheticDsl`、
`2=RoadEditingSource`。来源语言只有这两项。

`CompilationUnitBuilder` 的公开入口保持具体且封闭：

```rust
pub fn add_synthetic_module(&mut self, module: SyntheticModule) -> Result<&mut Self, DiagnosticBundle>;
// #296 在同一次 builder 事务中消费借用 bytes：
pub fn add_road_editing_module(
    &mut self,
    input: RoadEditingModuleInput<'_>,
) -> Result<&mut Self, DiagnosticBundle>;
```

#296 的 owner-qualified child 不能继续塞入现有 `module + stable_key` 查找形状。道路编辑
reader 产出的每个声明/引用必须使用上面的 private `TypedAstEntityAddress`；HIR symbol
table 以 `(module, typed address)` 查找，并按固定 owner-kind 父先子后顺序解析 owner。
CanonicalIdentity 随后严格按 Identity v1 registry 的完整 `EntityKind::required_tags()`
构造；parent StableId 只在适用 kind 中作为其中一项，不能替代 Movement/ManeuverPath
等实体的其他必需 tag。实际布局可以使用受计量 interner/ordinal 和共享 backing，不能
拼接 owner path 成伪 key，也不能让 HIR 按来源语言分支；地址 component、索引 capacity
和解析 scratch 全部进入现有 string/live-byte 账本。

具体方法消费 compiler 自身字段私有封装并进入同一个私有接入函数。不得公开
`add_module`、`OfficialFrontend` 特征、裸 `TypedAstModule` 或裸描述符/内容配对入口，
也不得让外部包实现接入特征。
共同接入必须按下列事务边界执行：

1. compiler 同包官方前端的 `finish` 从受检声明和规范来源记录一次性派生一个模块描述符、一个或多个
   文档描述符、逐文档来源记录、导入、共同声明与全部模块资源计数。字段私有性保证调用方不能重配
   其中任一部分。
   逐文档摘要和精确长度只能由前端对各文档的实际规范来源字节计算；模块文档集摘要只能按本节
   v1 原像从这些受检描述符聚合，二者都不能由调用方自报。
2. `add_*_module` 按值消费具体封装；道路编辑入口只借用原始输入，并在调用内部按值
   消费验证结果。道路编辑 add 成功后还把该模块的 location context 移入 builder，以
   不复用的 builder-local context index 与 admitted module record 绑定；内容移动到私有
   接入值；不得克隆完整声明、
   字符串或几何点，也不得再次编码来源、计算摘要或扫描声明重算资源。
3. 私有接入函数在修改构建器前一次性计算命名空间、全部 `sourceDocumentKey`、模块数、文档数、
   来源字节、导入、声明、引用、关系、身份字段、符号、字符串、机动门、等待区、路线
   出现记录、几何点和编译器控制存续字节数的候选累计值，并执行全部
   `CompileProfile` 检查。任一失败只返回规范诊断；构建器的模块、索引和计数保持不变，
   已消费模块被释放。
4. 全部检查成功后才移动模块及其来源位置 context handle、写入模块/文档索引并提交
   候选累计值。调用方加入顺序仍不是规范
   顺序；`build` 在全部模块到齐后统一验证未知导入和循环，并冻结依赖优先、命名空间
   字节序打破平局的规范模块拓扑顺序。来源文档序号在逻辑模块顺序之上，再按模块内完整
   `sourceDocumentKey` 的 UTF-8 字节序冻结；它是独立登记，不能从模块序号推导。
5. 精确来源载荷只在官方前端计算 SHA-256、长度、来源位置和来源专用诊断期间存续。
   `finish` 必须在返回具体模块前释放自有来源字节；接受调用方借用字节的前端不得为了
   共同接入复制全文。具体模块和 `CompilationUnitBuilder` 只保留已绑定描述符、来源
   位置、逐文档来源记录、声明与模块资源计数；HIR/MIR/LIR 和源映射不保留第二份来源全文。

这里的“全部”只指共同接入拥有的编译单元聚合维度：`ModuleCount`、`SourceDocumentCount`、
`ImportEdgeCount`、`SourceBytesTotal`、`DeclarationCount`、`TypedAstRecordCount`、
`ReferenceCount`、`RelationOccurrenceCount`、`IdentityFieldOccurrenceCount`、
`ManeuverGateCount`、`WaitingZoneCount`、`GeometryPointCount`、
`SymbolCount`、`StringItemCount`、`TotalStringBytes` 和接入后实际
`CompilerControlledLiveBytes`。`SourceBytesPerModule`、`SingleStringBytes` 与前端构造
峰值由具体前端在 `finish` 前检查；HIR/MIR/LIR 记录、诊断与保留容量维度仍由各自阶段
检查，各阶段的暂存与输出存储由该阶段的资源账本计量，并计入宿主总存续检查。共同接入信任字段私有模块携带的一次性模块资源计数，不重新遍历记录；
这既不会漏掉维度，也不会复制其他阶段的验证正本。其中 `ManeuverGateCount`、`WaitingZoneCount`
与 `GeometryPointCount` 属规范路网容量，共同接入的检查是早期检查，编译成功前仍按最终 LIR
统计检查一次（第 5.3 节）。

`SourceDocumentDescriptor` 是来源伴随记录，不是有类型抽象语法树领域记录，因此不能挤入
`TypedAstRecordCount`；既有模块头继续独立计为一条 typed AST 逻辑记录。#315 为多文档基数增加
独立 `SourceDocumentCount`，文档键仍纳入既有字符串条目数/字节数；`SourceBytesPerModule` 是该逻辑
模块所有来源文档原始字节长度之和，因而也界定任一单文档；`SourceBytesTotal` 继续跨模块累计。
每个文档恰好有一条 `SourceDocumentOrigin` 关联，因此不另增可独立漂移的来源记录基数
维度；来源角色、显示/审计来源字符串和共享驻留表必须分别计入既有
`StringItemCount`、`TotalStringBytes` 与 `CompilerControlledLiveBytes`。

共同接入使用第 5.3 节的具名配置档；每个具名配置档都声明 `SourceDocumentCount`，多文档
模块不再依赖配置档修订区分准入能力。常规档允许十八个来源文档，百万档允许
196608 个来源文档；来源文档按描述符独立计数，当前官方前端的一模块一文档约束另行执行。

LFCA 的一百万稳定静态实体端到端路径使用独立的 `LF-COMP-SINGLE-NETWORK-1M-STABLE-ENTITIES`；它不是
`LF-COMP-SINGLE-NETWORK-10K-STABLE-ENTITIES` 的隐式升级，也不改变既有生产基线。该配置档只由显式构造器选择，保持字段
私有、没有 `Default`/unlimited/调用方覆写。

`CompileProfile` 私有保存配置档身份、来源处理限额、规范路网容量与操作资源预算，不能由调用方
补字段或隐式升级。任何产生多文档模块的正式前端都必须在读取、哈希、解析或按规模分配前
按 `SourceDocumentCount` 检查。
第 5 项不改变逐文档 `sourceDocumentDigest`、`sourceRecordByteLen` 或 `SourceBytesTotal` 的逻辑
计数；文档集聚合只扫描紧凑描述符，不再次扫描来源字节，也不允许把调用方自报摘要变成可信输入。
来源字节存续期间的实际峰值必须由前端自身的 `CompileProfile` 检查覆盖；共同接入累计
`SourceBytesTotal`，并以释放后的实际
存续量检查编译单元级编译器控制存续字节数。由此不会把互不共存的多份来源
全文虚构为同时存续，也不会因摘要已经存在而漏掉总输入规模上限。

共同接入不需要特征对象（trait object）。若实现为代码组织使用私有枚举（enum）或封闭
特征（sealed trait），只允许每个模块一次的常数次分派，并且必须在进入
`TypedAstModule` 前消除；任何声明、引用、关系、
字符串或几何点循环都不得承担前端变体分支或虚调用。

职责归属保持互补：#315 只拥有共同表示、模块/文档独立登记与源映射不变量、原子接入、
生命周期和共享测试；#296 只拥有道路编辑来源契约及专用降阶。编译器前端是合成领域专用语言与道路编辑来源。

## 4. 阶段表示与内存所有权

### 4.1 有类型抽象语法树

有类型抽象语法树保留：

- 来源模块描述符；
- 声明种类、显式稳定键和有类型单位；
- 有类型未解析引用；
- 来源位置与来源链；
- 官方前端展开来源，但不保存运行时句柄或目标布局（Layout）。

现行规则把第一项扩展为同时保留一个逻辑模块的一个或多个
`SourceDocumentDescriptor`；该 descriptor set 是当前阶段表示，
Synthetic 只是其中恰有一份文档的具体前端。

同一个有类型抽象语法树模块内的声明按来源顺序保存，来源顺序只服务诊断和显式有序
语义，不能直接成为稳定标识或最终表顺序。

### 4.2 高层中间表示

高层中间表示完成：

- 来源模块、导入和命名空间的确定性解析；
- 符号表、有类型引用和循环依赖诊断；
- 单位规范化（Normalization）与默认值显式化；
- 合并编制时的覆盖声明；
- 每个解析结果到原来源位置的可追溯映射。

HIR 的内部引用使用编译器私有、有类型的 `u32` 区块分配键。该键只在本次编译有效，
不能进入 LIR、制品、语义差异或稳定诊断代码。

### 4.3 中层中间表示

中层中间表示完成 #292 支持子集内的全部全局静态语义：

- 道路走廊、道路区段、编制车道和车道图边的拓扑（Topology）关系；
- 路口、通行流向、机动路径、机动门和停止线；
- 信号、停车、横断面 / 准入和等待区绑定；
- 显式规范 `f32` 折线的几何（Geometry）连续性与交通边长共同校验（用
  `length_mm / 1000` 观察值）；
- 父项先于子项的标识闭包；
- 机动路径、机动门 / 等待区（路线出现记录不在编译器预计算，见 ADR 0029）；
- 所有者 / 成员关系、覆盖关系（Coverage）、唯一所有者和全局一致性。

MIR 可以使用临时哈希与缓存（Hash and Cache），但所有规范遍历都从显式稳定序列或
排序后的完整键产生。临时指纹（Fingerprint）命中后必须比较完整正本值。

#292 的编制交通长度、速度和停车标量仍以 `f64` 进入编译器，但准入先量化
再按毫米闭包检查；已提交热列与制品为整数毫米 / `mm/s`。准入后 Typed AST / HIR /
MIR / LIR 只带整数毫米或受检 `f32` SI，发射只写已提交值，不能由编译发射器再 round。规范空间几何沿用
ADR 0015 的有界规范 `f32`。这不是重新启动 #144 已形成“不迁移（no-go）”结论的残差
`f32` 生产迁移：ADR 0014 本身仍是 Accepted 历史证据；Spatial 精度条款已被 Accepted
ADR 0015 部分取代。现行一维合同是 ADR 0028。交通一维的窄化必须发生在准入，不能由编译发射器再 round。
若再改毫米量子或正本表示，必须原子修订编译器中间表示、可移植规范制品、共享静态
路网（Shared Static Network）、目标交通运行时和迁移预言机。

### 4.4 已验证规范低层中间表示

LIR 的每类表使用表类型专用的 `Ordinal<K>`：

```rust
#[repr(transparent)]
pub struct Ordinal<K> {
    raw: u32,
    marker: PhantomData<fn() -> K>,
}
```

精确实现可以用宏生成具名别名和 Rust 特征，但必须满足：

- `size_of::<Ordinal<K>>() == size_of::<u32>()`；
- 不同 `K` 之间不能隐式转换；
- 从 `usize`/记录数转换时检查 `u32` 上界；
- 表、区间或计数溢出时返回结构化诊断，不回退为 `usize` 布局；
- LIR 表冻结后使用 `Box<[T]>` 或等价连续不可变存储；
- 稳定实体表按“实体种类、规范标识元组（Canonical Identity Tuple）字节”排序并分配
  有类型逻辑序号；
- 所有者局部关系 / 出现记录按所有者序号、有类型角色和领域有序语义分配；
- 没有稳定身份的密集派生表行必须定义完整语义排序键和稳定并列裁决，不能回退到
  输入容器遍历顺序；
- 有序关系保留领域顺序并用连续平面区间表达，不能按实体表排序覆盖语义顺序。

LIR 必须保留后继可移植规范制品所需的完整规范标识元组原像，但不预先规定 #298 的线
格式。建议的内存形态是共享字段字节池、字段记录区间，以及每个稳定实体对应的实体
种类、`StableId128`、有类型逻辑序号和字段区间，而不是给每行复制字符串对象。

### 4.5 已验证源映射输入与编译结果

已验证源映射输入（Validated Source-map Input）与 LIR 在同一次成功编译中原子
冻结，但不属于静态路网语义。当前基线至少保存：

- 来源模块描述符、每个模块绑定的一份来源文档登记和来源链；
- 稳定实体的实体种类、`StableId128`、有类型逻辑序号与主要 / 关联来源位置；
- 所有者局部关系 / 出现记录的所有者稳定标识、有类型角色、本次编译局部序号与来源
  位置；
- 生成关系的推导链和贡献来源位置（contributing spans）。

一模块一文档基线已扩展为分离的来源模块描述符表、来源文档描述符表
与逐文档来源记录：每个文档显式关联所属逻辑模块和一条来源记录，模块级工具/转换来源链不能
替代该关联；编译单元按第 3.3 节的独立文档顺序冻结全局来源文档登记。从有类型抽象语法树
降阶到 HIR 时，每个声明、关系或诊断位置都把自身
`SourceLocation::source_document_key()`
解析为已登记文档序号，不能从所属模块序号推断文档。为避免后续记录热循环携带或比较
`Arc<str>`，共同准入建立并保留文档键到“所属规范模块序号 + 紧凑文档序号”的唯一索引，
`build` 原位冻结序号，源映射阶段复用该索引而不重新建表。每次解析还必须核对文档所属
模块；键缺失或跨模块错绑均返回结构化诊断。每条已冻结来源记录只保存解析后的序号和
区间；HIR/MIR 模块不保留“默认文档”键或序号。该内部序号不构成可持久制品编码承诺。

#296 道路编辑来源为每个模块建立字段私有的 `RoadEditingLocationContext`，统一拥有
intern 后的来源地址 namespace/key components、闭合属性路径、`canvas_selection` key 和
必要显示字节；完整 owner-qualified wire reference 不作为第二份字符串驻留。输入先以
`RoadEditingModuleInput::try_new` 验证 required expected document key；context 在 verifier
前以该 key 建立 `Input` identity，wire 失败只保留受检 trace。verifier 后 wire document
key 必须与 expected key 相等，语义 preflight 才补齐 `Verified` module/document identity
和稳定地址。

context 在进入任何返回对象前冻结为 `Arc` 或等价的共享不可变 owner。add 成功后 builder
接管 handle；后续 add 失败时 candidate handle 移入 `DiagnosticBundle`，bundle 对已经提交
module context 只复制 handle，builder 保留原 handle 并可继续使用；build 失败遵守同一
规则，成功编译时 `ValidatedSourceMapInput` 接管完整 handle 集合。禁止为了诊断深拷贝
context，Arc allocation/strong handle/vector capacity 和失败 retained bytes 全部预收费并
进入 `CompilerControlledLiveBytes`。道路编辑位置以不复用的 builder-local context index
+ context-local typed ordinal 寻址；规范模块重排携带 index 而不重编号，也不以 index
排序。ordinal 不进入 LIR、摘要、持久编码或规范排序；排序必须解析并比较实际来源地址、
属性 step 与 key bytes。

返回 `DiagnosticBundle` 后，candidate context、bundle handle vector 与 retained capacity
转为 caller-owned，不计入后续 compiler 调用；builder 仍持有的 admitted context allocation
继续只在 builder ledger 计一次。测试必须覆盖 caller 保留旧 bundle 时同一 builder 重试，
并把 compiler-controlled 与 caller-retained bytes 分开报告。

后继 #298 只能从同一个已验证编译结果（Validated Compilation Output）中的 LIR 与
该伴随数据原子发射源映射；不能从已经释放的 AST/HIR/MIR 重新猜测来源，也不能让
伴随数据补齐 LIR 缺失的身份字段、所有者或关系。LIR 语义摘要不包含来源位置或来源链；来源变化可以只改变源映射精确字节，而不改变 LIR 语义或稳定标识。

## 5. 编译遍、确定性与失败原子性

### 5.1 首版编译遍顺序

```text
前端解析与类型化
  -> 校验来源模块描述符与导入图
  -> 解析命名空间、模块、符号与单位
  -> 规范化默认值与编制覆盖声明
  -> 展开合成领域专用语言构造
  -> 构造拓扑与显式规范几何
  -> 绑定信号、停车、准入和等待区
  -> 证明稳定标识所需的所有者与引用关系
  -> 按父项先于子项派生规范标识元组与稳定标识
  -> 校验其余全局语义
  -> 冻结确定性实体与关系顺序
  -> 预计算机动路径、机动门和等待区索引
  -> 冻结已验证规范低层中间表示
  -> 冻结已验证源映射输入与成功诊断
```

每个编译遍消费前一阶段的只读视图或取得其所有权，并把暂存数据与输出写入独立
区域。编译遍只有在本阶段错误级诊断为零时才能提交输出。整个编译单元只有在全部
编译遍成功时才能返回完整 `CompilationOutput`。

本顺序是 `network-compiler.md` 规范顺序的实现收窄，不是对上游顺序的修订。来源格式升级
由相应几何文档或导入前端接入；静态执行约束与分区规划提示必须加入同一 MIR/LIR 管线；
规范制品、源映射 / 语义差异和共享静态路网只能在相应位置增加编译遍或发射器，不得在
后端补语义。

### 5.2 确定性规则

干净单工作线程编译是规范预言机：

- 来源模块图中没有依赖关系的并列节点按完整 `authoringNamespaceId` 排序；
- 符号解析不依赖声明插入顺序，显式有序领域值除外；
- 哈希表只做查找（Lookup），不直接迭代产生诊断、有类型逻辑序号或输出；
- 诊断按“来源模块规范顺序、`sourceDocumentKey` UTF-8 字节、来源位置起止行列、
  诊断代码、严重程度、有类型载荷、完整稳定键”形成全局规范顺序；
- 并行分片必须由规范键确定，合并必须使用固定树或稳定串接顺序；
- 墙钟时间（Wall Clock）、指针 / 地址、随机种子、线程完成顺序和平台 `usize` 均
  不得进入结果；
- 干净重复编译、不同哈希种子、声明置换和受支持平台必须产生相同 LIR 语义摘要；
- 后继可移植规范制品实现后，干净编译、增量编译和并行编译还必须逐字节一致。

当前规范预言机是干净单工作线程编译。并行和增量不得通过公共接口泄漏线程数、
分片号或缓存身份；只有实际的编译器工作负载（Workload）证明收益后才能增加
生产依赖。

### 5.3 编译资源上限

编译配置档（Compile Profile）的精确类型 `CompileProfile` 是显式输入，不提供隐式
无限生产模式，也不得以 Rust `Default` 或来源自报字段绕过宿主选择。公共面提供
`CompileProfile::single_network_10k_stable_entities()` 与 `CompileProfile::single_network_1m_stable_entities()`。调用方必须显式选择具名
配置档，测试可以在包内构造更小边界，但不能获得无限配置。字段保持私有，避免把内部阶段
布局变成公共兼容面。配置档的定义方式由 [ADR 0035][adr-0035] 决定，受控分配的记账由
[编译器资源账本][resource-ledger] 承担。

**四类边界。**编译资源合同分为四类边界，每类只约束自己领域的对象，不跨领域借用维度：

| 边界         | 维度或约束                                                                                                                                                                                      | 执行方                       |
| ------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------- |
| 来源处理限额 | 模块、来源文档、导入边、单模块/总来源字节、声明、Typed AST/HIR/MIR/LIR 记录、有类型引用、来源关系出现记录、标识字段出现记录、符号、字符串项、单字符串字节、总字符串字节、诊断                   | 编译单元准入与编译管线       |
| 规范路网容量 | 稳定实体、机动门、等待区、规范关系出现记录（`CanonicalRelationCount`）、规范几何点、分流邻接关系行（`DivergingBranchCount`）                                                                    | 编译端与外部 LFCA 的消费入口 |
| 制品格式边界 | 调用方 `FormatLimits` 与线格式原语硬上限                                                                                                                                                        | 格式预检                     |
| 操作资源预算 | 编译器控制总存续字节（`CompilerControlledLiveBytes`）、保留容量字节（`RetainedCapacityBytes`）、策略访问工作量（`PolicyValidationWorkUnits`）、分流搜索边数（`DivergingBranchSearchEdgeCount`） | 编译器资源账本               |

具名配置档组合一份来源处理限额、一份规范路网容量与一份默认操作资源预算，每个配置档都
包含全部维度，不存在“该配置档未定义此维度”的状态。来源处理限额只在编译单元准入与编译
管线内执行，不用于约束外部制品；字符串与来源关系维度均为来源侧口径。编译器资源策略
造成的正常拒绝只来自来源处理限额、规范路网容量与操作资源预算；调用方 `FormatLimits` 与
线格式硬上限造成的拒绝另属格式边界。阶段暂存峰值、输出逻辑字节与存续峰值由资源账本
报告，不是限额；原 `StageScratchBytes`、`OutputBytes`、`PortableObjectBytes` 与
`PortableBundleBytes` 已删除。

**实现类型。**配置档持有 `SourceProcessingLimits`、`CanonicalNetworkCapacity` 与
`OperationResourceBudget`。来源和操作维度分别为 `SourceProcessingDimension`、
`OperationResourceDimension`；规范维度使用 `CanonicalNetworkDimension`。各政策只接受
本领域维度或事实，通用 `CompileLimitDimension` 仅用于拒绝诊断，不用于生产政策查询。
`CanonicalConsumerPolicy` 只组合规范容量与操作预算；公开策略检查接收该类型，
账本与策略工作量计数器仅接收 `OperationResourceBudget`。外部 LFCA 的容量拒绝由
`PortableEmissionError::CanonicalCapacityExceeded` 携带 `CanonicalInputSide`、
规范维度、实际值和上限。

**规范路网规模与制品结构统计。**规范路网规模是一份最终规范路网实际包含的上表规范路网
容量各维度的数量，只与规范路网容量比较。制品结构统计是一份物理制品实际包含的行、字段、
UTF-8 字节、向量元素、来源位置、路径步、变化行与 before/after 载荷，只作为资源计划的
输入，不与任何限额维度比较。路权策略局部成员等其他逻辑记录登记为规范统计，按实际规模
进入资源计划，不自动增设公开上限。

**策略访问工作量。**`PolicyValidationWorkUnits` 是一次 MIR 策略校验中登记的访问预算，
与来源侧 `RelationOccurrenceCount` 独立。一次查询尝试、被扫描的选择器或关系成员、归并
比较、策略／规则访问，以及登记的逐项标记扫描各计一个单位；批量访问在执行前一次计费。
未命中或被准入规则拒绝的查询仍计费；两遍展开各自发生的受检遍历分别累计；全部策略
共用一次计数，临时表释放不会退还已消耗的工作量。计费点限定于 MIR 策略校验的现行
受检遍历，不把未插桩的排序、二分内部比较或其他编译阶段宣称为已计量。

计数在每次校验开始时归零，无策略时为零。累计不超过预算时允许继续；下一批访问使
累计超过预算时，在该批访问前按 `PolicyValidationWorkUnits` 返回资源诊断，报告预算
与本批尝试后的累计值，不交付部分编译输出。重新编译使用新的计数；不同充足预算不能
改变规范语义或制品字节。成功输出的 `CompilationMetrics::policy_validation_work_units`
报告本次消费量，该报告不参与规范身份。常规档预算为 1000000 单位，百万档为
16000000 单位；后者保持既有遍历保护水平，前者以登记资格负载验证。预算是独立宿主
政策，不从来源关系包络推导，也不直接等于某次实测最大值。

**分流搜索边数。**编译器在最终 LIR 上按[跟车设计 §6.6][diverging-leader] 求出分流邻接关系。搜索时，
后车分支或前车分支每延伸一条边计 1，全部分流点共用一次计数。累计超过
`DivergingBranchSearchEdgeCount` 时编译失败，诊断指出分流点、当时的两条分支、预算和累计值，不交付
部分输出。这项预算只限制搜索的工作量，不改变求出的关系。
求出的关系属于 LIR：每一行以及两条分支经过的每条边各计一条 LIR 逻辑记录，与其余各表合计后，在冻结
关系之前按 `LirRecordCount` 检查。

策略临时索引行数只用于求实际存储字节并检查操作内存预算。工作量预算采用 `u32` 有限
值；访问计费先于追加规则展开行和让行目标行，因此这些行的索引可表示性由工作量上限
保证，不能把索引边界误报为来源关系超限。此合同不新增取消入口，也不承诺墙钟期限。

**规范计数定义。**规范路网容量的每个维度有一份计数定义，编译端与消费端各自独立投影，
两侧对同一规范路网的结果逐维相等：

| 维度                     | 计数定义                                                                   | LIR 投影                       | LFCA 投影                                            |
| ------------------------ | -------------------------------------------------------------------------- | ------------------------------ | ---------------------------------------------------- |
| `StableEntityCount`      | 最终规范路网中的稳定实体                                                   | 各稳定实体表记录数之和         | 身份表行数                                           |
| `ManeuverGateCount`      | 最终规范路网中的机动门                                                     | 机动门记录数                   | 机动门实体表行数                                     |
| `WaitingZoneCount`       | 最终规范路网中的等待区                                                     | 等待区记录数                   | 等待区实体表行数                                     |
| `CanonicalRelationCount` | 登记为容量计数对象的规范关联出现记录（本版 role 1–32），含编译器派生的关系 | 按角色登记的唯一投影逐角色计数 | 按角色登记的唯一投影逐角色计数                       |
| `DivergingBranchCount`   | 分流邻接关系的有向分支对，见[制品格式 §3.7.2][diverging-branch-format]     | 分流邻接关系记录数             | 分流邻接关系表行数                                   |
| `GeometryPointCount`     | 规范几何点记录                                                             | 规范点与冲突区区域点记录数之和 | 车道边与设施带几何的点记录、冲突区区域环的点记录之和 |

`CanonicalRelationCount` 的参与集合与每个角色的唯一计数投影以[可移植规范制品 §4.3][role-registry]
的 `sourceRelationRole` 登记“规范关系容量”列为唯一定义：本版为 role 1–32，role 33–36 的
路权策略局部成员不计入。一个出现位置由所有者实体、角色及该角色规定的局部序号确定；不按
端点去重，不同角色、owner 或合法出现位置分别计入，物理上写在实体字段、向量还是关系表
不改变计数；同一已登记关联的双向物理表示只按其唯一投影计一次；未登记的字段引用不计入。
role 19 按每条 `SignalPhase.states` 状态记录计 1；role 28、29、32 按实际存在的车道边几何、
设施带几何与冲突区区域记录各计 1，与几何点数无关。

容量计数与 LFSD 差异通道分别定义：role 19、28、29、32 的变化仍只进入 StaticRule 或
Geometry，不因计入容量而生成 RelationChange。现有发射期关系投影自校验比较的 LIR 规范关系
元组与 LFCA 关系元组只覆盖 Relation 通道，不等于容量计数；迁移核对时，容量计数等于现有
Relation 元组数加上全部 `SignalPhase.states` 记录数与三种几何记录数，但合同以角色登记为
准，不以某次发射的计划辅助函数代替。容量投影只计数，不为此建立和排序完整的关系元组。
规范容量的值类型、计数定义与关系角色登记放在 `laneflow-static-contract`，校准常量与 LIR
投影留在编译器。

**操作资源预算的执行。**每个宿主发起的顶层操作（编译单元准入、编译、发射、宿主直接调用的
公开检查）持有一个资源账本；发射期调用的策略检查共用发射账本。每个编译遍在任何与计数
成正比的分配前按实际计数求出计划峰值，账本按存续与已准入预留之和核对
`CompilerControlledLiveBytes`，超出即在分配前拒绝；受控分配只能从已准入的计划取得授予，
本遍同时存续的授予之和超出计划峰值属编译器记账缺陷，报告为内部错误。发射的内存对象树、
编码缓冲、实体索引、比较投影、变化行与内存发射对象字节全部计入发射账本。输入归属、
预留守恒、存储绑定、计量口径与预算耗尽后的错误出口见[编译器资源账本][resource-ledger]。
MIR 策略校验的 `WorkBudget` 使用独立操作预算 `PolicyValidationWorkUnits`，计量合同见
本节上文；前端及其他阶段的工作量保护、取消机制按 ADR 0035 第 3 节第 9 条另行立项。

**规范路网容量的执行。**

- **生产端**：编译成功前，最终 LIR 的规范路网规模必须不超过所选配置档的规范路网容量；
  能够提前得知派生规模的阶段可以更早拒绝。编译单元准入对稳定实体、机动门与等待区，HIR
  计划对规范几何点的现有检查可以作为早期检查保留，但不是唯一执行点。来源处理限额通过
  不保证规范路网容量通过，编译派生的规范路网超出容量时按规范路网容量正常拒绝。
- **差异 base**：`PortableDiffBase::Artifact` 的 base 按本次发射所选配置档的规范路网容量
  准入；超出时报告 base 一侧与超限维度。需要以更大的既有制品为 base 时，调用方选择规范
  路网容量覆盖它的配置档。
- **消费入口的政策**：外部制品的消费入口需要规范路网容量、`FormatLimits` 与操作资源预算
  （或已绑定该预算的操作上下文），不读取来源处理限额；具名配置档负责提供这些政策。
- **公开检查入口**：`check_portable_policy_diff`、`check_portable_policy_sources` 等接收调用方
  字节的公开检查入口，对其接收的每份 LFCA（含差异 base）独立执行规范路网容量准入，不得
  假设这些字节来自本次编译，也不信任生产端自报的计数。LFSM 与 LFSD 不另设容量：LFSM 的
  来源位置、贡献来源集合、路径步与 owner-local 来源记录，LFSD 的各变化表行与 before/after
  载荷，按制品结构统计进入检查计划；外部 LFSD 声明的变化行数不作为可信的计划依据。
- **顺序**：格式预检并借用扫描，取得制品结构统计与可直接求出的规范路网规模；超出容量的
  输入在此拒绝，错误标明输入一侧与规范路网容量维度；再按制品结构统计求出索引与检查的计划，经
  账本准入后建立索引；完成需要索引的检查后才返回相应的受检能力。早期扫描得到的规模可以
  用于拒绝，不表示完整语义检查已经通过。
- **闭包**：消费者选用的规范路网容量逐维不小于生产者时，消费者的容量准入必然通过；完整
  操作成功另需格式版本受支持、对象满足 `FormatLimits`、计划在操作资源预算内与该入口负责
  的检查通过。生产时的配置档不写入制品。

**差异发射计划。**差异发射的计划必须覆盖最大变化量，而不只是零变化：两侧索引与比较
投影、变化行中 before/after 载荷副本、策略变化的字段与 key 分配、排序记录与返回行缓冲，
以及实体、关系、几何、静态规则、空间和策略各变化表在最终对象组装前的同时存续。差异
路径中现有按 `(EntityKind, StableId128)` 建立的有序映射改为按实体索引顺序排列的连续表，
几何比较借用受检视图，使计划取闭式上界。实体字段修改行按 base 实体种类的可修改字段数
计入，不简化为“每个实体一行”。

**发射端目标索引。**LIR 实体规范顺序按完整 Identity v1 原像排序，决定 typed ordinal、
实体与关系编码，本设计不改变它；它不是 StableId 字节序，不能直接用作 StableId 查找排列。
目标 LFCA 的 StableId 排列由发射上下文建立一次：一份发射器侧目标实体索引供目标关系投影
自校验与 LFSD 构建借用，经发射账本授予，存续到 LFSD 构建结束。差异 base 来自既有制品，
仍按原规则建立索引并检测重复。`check_portable_policy_diff` 继续从最终字节独立建立检查
视图，不借用发射器索引；ADR 0024 的 `check_post_emission_bundle` 合同不变。验收须包含
Identity 原像顺序与 StableId 顺序不同的固定向量，核对查找、差异结果与规范制品字节均正确。

**格式边界。**两类边界分开：线格式可表示范围与分块、字段、向量等原语硬上限由格式版本
冻结；`FormatLimits` 是调用方接收预算，`max_object_bytes` 的默认 4 GiB 不是线格式硬上限。
单个可移植对象的字节只受这两类边界约束，调用方选择更小的 `FormatLimits` 后发生拒绝属于
正常输入边界。字符串的格式合法性与字段值长度同属格式合同。

单对象字节不以配置档推导的静态上界证明，证明义务按下表分开：

| 检查               | 输入与责任                                                                                                                                 |
| ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------ |
| 配置档校验         | 维度归属、单位、值域、相关整数与平台可表示性、失败出口最低额度                                                                             |
| 具体对象的格式检查 | 按实际编码结构作受检尺寸计算，执行 `FormatLimits` 与线格式硬上限                                                                           |
| 静态生成上界证明   | 不是配置档校验的组成部分；生产端如需保留，须列出完整依赖（来源处理限额、规范路网容量、独立字段合同、对象种类与差异两侧约束）并限定证明范围 |
| 配置档资格验证     | 用公开承诺的工作负载验证编译、发射与差异操作成功                                                                                           |

规范路网容量不约束来源文档、来源位置、贡献来源集合、路径步与文本载荷等制品结构量，不足
以单独推出单对象字节上界。生产端的上界分析可以使用来源处理限额，但这不构成外部消费者
按来源处理限额准入的理由。

成功候选的三个对象各受接收
预算 `M` 约束，最终候选字节不超过 `3M`，不另设 bundle 维度；单次发射的磁盘总字节不是
编译器资源预算，暂存存储额度和并发任务治理由宿主负责。内存发射路径的对象字节计入发射
账本。

**配置档校验。**每个具名配置档必须通过：

1. **维度归属**：每个维度属于正确的边界，单位与范围明确；容量兼容比较只发生在同一领域
   的同名维度之间。
2. **整数与平台可表示性**：维度值、相关常量与乘加在受检算术下可表示，转换为 `usize` 的值
   在目标平台可表示。单对象字节不在本项以容量推导的上界证明。
3. **失败出口额度**：操作资源预算不小于入口预留的失败诊断额度。

**配置档资格验证。**每个具名配置档须兑现其公开能力：

1. **可成功规模**：对来源处理限额中除 `DiagnosticCount` 外的每个维度，与规范路网容量的
   每个维度，至少有一组负载达到该维度的可达上限，并正向完成编译、单制品发射与下表中的
   正向差异场景，账本存续峰值不超出操作资源预算。一组负载包括基准输入和各场景规定的变体，
   按这些输入的逐维最大值判断是否达到上限；它可以同时使多个维度达到上限，不要求每个场景
   都使用达到上限的输入。无法单独逼近上限的维度须在测试中说明由哪个维度连带约束。必过
   检查按 ADR 0035 §6 分配各组负载执行的场景。
2. **两侧统计一致**：同一规范路网的 LIR 统计与最终 LFCA 独立统计逐维相等，且与固定向量
   的明确期望数值相等，不只断言两侧结果相同。关系计数的固定向量包含 role 19、28、29、32；
   改变灯色、几何坐标或只增加某份几何的点数时 `CanonicalRelationCount` 不变（后者使
   `GeometryPointCount` 增加）；双向表示不重复计数，不同出现位置不被端点去重；通过容量
   检查的输入，LFSD 原有通道与规范制品字节不变。
3. **诊断保留**：`DiagnosticCount` 只在失败路径验收。成功编译输出不含错误诊断，因此不构造
   “满额诊断且成功发射”的输入。至少覆盖恰好 16 条错误诊断、至少 17 条错误诊断并设置
   截断状态、后发现的较小规范键替换已保留项，并确认不返回成功编译输出或部分发射候选，
   诊断收集不超出操作资源预算。
4. **账本一致性**：常规测试中任何时刻每个编译遍同时存续的授予之和不超出其计划峰值，
   存续与预留之和不超出操作资源预算，分配请求全部来自授予，编译遍结束时无未归还授予。
5. **预算耗尽的错误出口**：操作资源预算耗尽时仍能返回错误、释放已持有资源并允许下一次
   操作。
6. **性质测试**：等价来源经不同前端构造后规范路网规模一致；纯来源表示变化（如来源重排）
   不改变规范路网规模；provenance 长度变化影响制品结构统计与实际成本，不改变规范路网
   规模；同一规范路网、同一规范路网容量下使用不同规模的合法来源映射，规范统计不变，
   格式检查与资源计划随实际结构变化；同一实体多个
   字段变化时 LFSD 计划按字段数覆盖；同一合法输入在不同但都足够的容量与操作资源预算下
   规范输出字节一致；重复身份、错误引用与计划不足不能绕过分配授予；全部拒绝路径维持
   账本守恒与失败原子性。

差异发射的验收场景分正向与负向：正向场景验证预算内成功；负向场景验证超出规范路网容量或
操作资源预算时，在分配前按指定维度拒绝。“通过验收”指结果符合该场景的期望，不指每个被测
操作都返回成功。

| 场景                             | 期望 | 主要覆盖                                         |
| -------------------------------- | ---- | ------------------------------------------------ |
| Genesis                          | 成功 | 单侧全量新增                                     |
| 以自身为 base                    | 成功 | 双侧索引、比较工作集、零变化                     |
| 两侧 StableId 不相交             | 成功 | 全量删除与新增，变化行数达到两侧实体数之和       |
| 身份保持、几何或策略内容大量修改 | 成功 | before/after 载荷与多个变化表同时存续            |
| 关系重连或有序关系变化           | 成功 | 分组工作集与差异输出同时存续                     |
| base 超出规范路网容量            | 拒绝 | 建立索引前按 base 一侧与对应规范路网容量维度拒绝 |
| 双侧组合超过操作资源预算         | 拒绝 | 分配前按 `CompilerControlledLiveBytes` 拒绝      |

不要求所有双侧极限组合都在操作资源预算内成功：配置档允许的组合必须成功；超过操作资源
预算的组合在分配前按该预算的维度拒绝。以下两个命题也不是要求：“来源处理限额全部通过则
规范路网容量必然通过”，“规范路网容量全部通过则任意操作组合必然在操作资源预算内”。

`LF-COMP-SINGLE-NETWORK-10K-STABLE-ENTITIES` 的配置档校验、两侧统计一致、诊断保留与账本一致性，
以及按 ADR 0035 §6 列入合入前的可成功规模与差异场景，须由自动运行的必过检查执行，任一项失败
即阻断合入；不得只放在没有自动执行入口的测试中，也不得只由定时任务或手动触发执行。只有其余
各组超出必过范围的补充场景可以由定时任务承担。`LF-COMP-SINGLE-NETWORK-1M-STABLE-ENTITIES` 的
配置档校验同样须由必过检查执行，可成功规模由百万档端到端证据入口承担。资格验证失败时
只能调整来源处理限额、规范路网容量或操作资源预算。`CanonicalRelationCount` 按 role 1–32 的口径取值，不直接
复制来源侧 `RelationOccurrenceCount`，也不沿用现有关系元组数量。落地顺序为：建立统计定义
与两侧统计实现 → 由最终规范统计与支持的工作负载给出经批准的初始值 → 两端执行 → 完整资格
验证及必要的再校准。

`CanonicalRelationCount` 的初始值取资格工作负载最终规范统计的上包络，不留余量。
`LF-COMP-SINGLE-NETWORK-1M-STABLE-ENTITIES` 取百万档端到端证据入口的混合工作负载在一百万稳定实体时的
实测值 `1406986`；该工作负载在 10000、100000 与 1000000 三档的规范关系出现记录分别为
14054、140692 与 1406986。常规档取下列十一组工作负载的规范关系上包络 71773。
历史 P100 逐维包络未绑定合法生产工作负载，不再作为现行配置档；历史 3602/3603 探针
只说明某种表示的来源字节边界，不能解释为实体容量。

**常规档用途与工作负载。**常规档保留的独立用途是：宿主在较小操作资源预算下编制一个
完整的局部路网，例如走廊、路口群与局部道路编辑结果。一次操作的输入仍须包含完整逻辑
路网及其依赖；“局部”不表示增量编译、把一个大路网切块绕过容量，或运行时车辆规模。
百万档承担较大的单路网编制。两档的容量关系必须逐维比较，不能解析名称推断。

公开规模为 **10000 个稳定实体**，单次受控存续预算为 **268435456 B（256 MiB）**。
它们组成 `LF-COMP-SINGLE-NETWORK-10K-STABLE-ENTITIES` 的公开规模与操作政策。
预算表达宿主为一次操作提供的资源；实测用于检验承诺操作，不把峰值直接设为预算。
受控请求字节不含宿主已有输入、编译输出或基线制品、分配器开销、文件暂存及进程其他
内存。编译后保留容量为 **16777216 B（16 MiB）**，是独立宿主政策；当前编译器零保留，
不能据此声称已经验证了可达的十六 MiB 缓存复用边界。

[常规档负载测试][regular-profile-workloads]通过正式合成前端与道路编辑前端构造互补
负载。初始取数使用有限百万档，最终资格入口从前端构造、共同准入、编译到发射使用
完整常规档；百万档端到端入口独立保留。
十一组都含 12 个道路编辑冲突单元（每单元 35 个稳定实体）、2 个共享准入实体和 1 个
覆盖全网的路权策略集。每个合成单元含一条机动路径、等待区、车道组、停车设施与车位；
`S` 个门分别使用 `S` 个信号组，控制器有 `S` 个相位，每相位有 `S` 条状态；`S+1` 条车道边
通常各取 `P` 个共线几何点。合成单元实体数为 `14 + 5S`。稠密信号组和所有联合压力组另有一条独立车道边及其坐标框架。
当 `P = 65` 时，首个合成单元的入口边少取两个内点以抵消独立边的两个端点。其余实体用合法参与者类别补齐。
每个道路编辑冲突单元含 4 条设施带及其真实前端生成的几何、1 个四点冲突区域和 2 条参与者流。
这些是确定性的结构压力负载，不是城市交通质量或典型路口形态的认证。

| 工作负载           | `S` | `P` | 合成单元 | 补齐实体 | 稳定实体 | 机动门 | 等待区 | 规范关系出现记录 | 规范几何点 | LIR 逻辑记录 |
| ------------------ | --: | --: | -------: | -------: | -------: | -----: | -----: | ---------------: | ---------: | -----------: |
| 混合语义           |   2 |   2 |      399 |        1 |    10000 |    822 |    399 |            14168 |       2682 |        28904 |
| 稠密信号状态       |  32 |   2 |       55 |        5 |    10000 |   1784 |     55 |            71773 |       3920 |        90978 |
| 高几何点密度       |   2 |  65 |      399 |        1 |    10000 |    822 |    399 |            14168 |      78093 |       179726 |
| 联合压力           |  32 |  65 |       55 |        5 |    10000 |   1784 |     55 |            71773 |     118263 |       319664 |
| 多模块联合压力     |  32 |  65 |       55 |        5 |    10000 |   1784 |     55 |            71773 |     118263 |       319664 |
| 长文档键联合压力   |  32 |  65 |       55 |        5 |    10000 |   1784 |     55 |            71773 |     118263 |       319664 |
| 曲线联合压力       |  32 |  65 |       55 |        5 |    10000 |   1784 |     55 |            71773 |     128511 |       335600 |
| 来源与曲线联合压力 |  32 |  65 |       55 |        5 |    10000 |   1784 |     55 |            71773 |     128511 |       335600 |
| 策略成员联合压力   |  32 |  65 |       55 |        5 |    10000 |   1784 |     55 |            71773 |     118263 |       380733 |
| 贡献来源联合压力   |  32 |  65 |       55 |        5 |    10000 |   1784 |     55 |            71773 |     118263 |       319664 |
| 全组合压力         |  32 |  65 |       55 |        5 |    10000 |   1784 |     55 |            71773 |     128511 |       396669 |

基础组织使用三个模块、三个来源文档、两条导入边：合成交通模块、道路编辑冲突模块，以及
导入前两者的合成策略模块。多模块组将完整合成单元按编号分配到 16 个不同命名空间，合计
18 个模块、18 个文档、17 条导入边；全网仍在同一编译单元内编译，不拆分容量准入。该重组
保持规范计数，命名空间变化会改变对应稳定身份，不能据此声称修订身份保持。

长文档键组的合成文档键为 1024 B，道路编辑文档键为 53 B。道路编辑外部文档身份在
`RoadEditingModuleInput::try_new` 先执行独立的 53 B 限制；测试验证 53 B 可建立借用输入、
54 B 被此入口拒绝，不把它归因于编译配置档的 `SingleStringBytes`。这与两种官方前端当前
均采用一模块一文档的连带约束一起，限制来源资格输入的构造范围。

曲线组把道路编辑中纵向跨度为 30 m 的走向和内部边从一段直线改成两段三次贝塞尔曲线，横向控制点
偏移为 0 或 3 m，端点切线沿纵向；使用 `Balanced5Cm` 与 `Balanced2Deg`，同时覆盖中心线
与设施带偏移几何。来源与曲线联合压力组组合多模块、长文档键和这些曲线。曲线变体增加
10248 个规范几何点而不改变规范关系出现记录数；这些具体曲线不代表任意曲率或所有几何档位。

路权策略覆盖全部门和参与者流，分别使用受保护信号组与无信号解释。基础组的参与者流
同优先级；策略成员组增加 16 条策略依据，每个门在兜底规则外增加一条显式类别规则，
所有门与流规则均引用这 16 条依据。24 条参与者流分成 12 对，每对增加一条有向让行关系，
让行方引用同一间隙参数档。贡献来源组为每个策略成员增加四个不同来源跨度；全组合组
将上述两组与多模块、长文档键和双段曲线组合。策略局部成员和贡献来源不会增加规范
规模，却会影响来源处理、LIR 或制品及差异的成本，不能用规范路网容量代替操作预算。
role 19 状态记录数分别为 1596 或 56320，
role 28 车道边几何记录数分别为 1269 或 1888，role 29 设施带几何记录固定为 48，role 32
冲突区域记录固定为 12。LIR 六维统计及以上 LFCA 角色投影均有固定期望；发射器另独立核对
LIR 与 LFCA 的完整规范统计。

在 Windows x86-64、Rust 1.99.1 下，十一组的编译、内存／文件 Genesis
发射、自身 base、身份保持的限速／灯色／几何修改、相位有序关系反转和身份完全不相交的
差异均在 `FormatLimits::HARD` 接收条件下成功；两个公开策略检查入口及后发射检查通过。
每组的五类内存／文件配对操作对相同输入、provenance 产生相同三对象字节。混合组的来源重排、
联合压力组仅增长文档键或增加贡献来源时，规范规模与修订身份保持，来源绑定改变；只将发射 provenance
增长至 128 B 时，修订身份与来源绑定保持，制品结构字节随之增加。

LFRE 5 的资格验证中，编译受控峰值最大为 **74604208 B**，内存发射为 **205581467 B**，文件
发射为 **151218133 B**；三项峰值均出现在全组合压力的身份不相交操作的编译或发射阶段。
LFRE 7 在同样的十一组负载及身份不相交变体上重测，来源记录累计最大为 **8729266 B**。走廊和区段写入命名区间向量，单边车道省略切点向量。命名区间在全修订独立计数，常规档上限为 128,511 行，百万实体档为 16,000,000 行。编译峰值采用现有编译资源模型，发射采用资源账本受控
请求字节，两种口径分别记录，不互相替代；这些数字不是墙钟或实际进程堆峰值。

LFRE 9 与合成前端 6 的每组负载在首个合成模块中含一份车型。走廊与区段的必需空间隔向量使每组负载的来源记录比 LFRE 8 增加 776 B。

旧版负载记录（LFRE 10 与合成前端 7）重测同一组负载：单模块最大值为 **6802754 B**，全组合身份不相交输入的总值为
**8737215 B**。该输入的编译受控峰值为 **73342525 B**，内存及文件发射的账本峰值分别为
**205585163 B** 和 **151219637 B**，均低于 256 MiB。

LFRE 11 和合成前端 8 显式保存设计车辆。按这组负载逐份核算，单模块上界为 **6836438 B**，全组合身份不相交输入的上界为 **8771915 B**。LFRE 12 与合成前端 9 移除车辆配置后，对应上界分别为 **6836398 B** 和 **8771867 B**。操作预算另计冲突门净空搜索，沿普通连接及实际机动逐条检查，至下一道门或满足最小可用空间为止。

内存发射直接在唯一持有的最终共享字节中编码，省去完整中间缓冲及其复制，账本授予仍
覆盖最终存储和完整生命周期。以 `268c14f9` 为优化前对照，同一全组合身份不相交操作的
受控峰值从 275981777 B（263.2 MiB）降至 205581467 B（196.1 MiB），减少约 25.5%，
在 256 MiB 下余量约 59.9 MiB。对照输入曾超限约 7.2 MiB，这条负面证据说明：规范容量
相同并不足以推断双侧差异预算；当前通过来自真实存储优化，未提高预算或缩减输入。

[独立分配器回归][regular-profile-allocations]对同一操作记录的累计分配请求从
792027752 B 降至 641258705 B，减少 150769047 B，恰为两次 LFCA 编码与各一次 LFSM、
LFSD 编码所省去的四份缓冲。两种实现返回候选持有的请求字节均为 115941070 B；候选
释放后本次请求全部归还。累计请求与账本释放加转交总量仅相差固定控制结构开销，确认
没有通过漏账制造峰值改善。这是内存请求与存续的结论，不是墙钟性能结论；文件路径峰值
保持 151218133 B，返回制品字节不变。当前继续采用 256 MiB 操作预算。

必过检查中，混合语义、长文档键联合压力、全组合压力三组与下述分流密集负载执行全部五类操作，
每类操作都做内存与文件发射。按各组基准输入及其变体的逐维最大值计，前三组合起来使下表除
`DiagnosticCount` 外的来源处理维度，以及除 `DivergingBranchCount` 外的规范路网容量维度达到
登记值；`DivergingBranchCount` 由分流密集负载达到。其中 `SourceBytesPerModule`、
`SourceBytesTotal` 与 `TotalStringBytes` 只有身份不相交变体达到登记值。十一组与分流密集
负载中，各类操作的内存与文件发射峰值都出现在全组合压力。其余八组执行编译与 Genesis 的内存、
文件发射，完整的五类操作由 `Evidence` 工作流每日执行。

必过检查断言执行全部操作的各组合起来达到上述每个登记值，缺任一维度即失败。每日用例执行十一组与
分流密集负载的全部操作，按操作和发射方式列出各组峰值；峰值最大的一组不在必过检查中执行全部
操作时，该用例失败。

首次采用这一分配时，以及负载、登记值、操作资源预算、分配计划或账本的变更可能改变峰值时，
须用十一组与分流密集负载，按操作和发射方式分别重新核对上述覆盖与峰值。某项峰值的最大者
若变为其余八组之一，须让该组也在必过检查中执行全部五类操作，或重新裁定这一分配。

上述十一组负载都没有分流，分流邻接关系的行数为 0。另有一组分流密集负载登记这一维度：2499 个互不
相连的分流点各有左、中、右三条分支，加上两个具有继承关系的参与者类别和一个坐标系，共 9999 个稳定实体，
关系为 **14994** 行。它的内容修改改变全部车道边的限速和几何；关系重连使每个分流点的两条分支改接到
别的分流点，稳定身份与分流邻接关系的行数不变。五类操作都在常规档内完成。

**完整常规档政策表。**以下来源值为这十一组及其身份不相交变体的逐维上包络，不加额外余量，
不是任意一万个实体输入的普遍上界。新增形态后须重新取数；下文具名配置档完整登记这些值。

| 来源处理维度                   |  登记值 | 计数对象或单位                                           |
| ------------------------------ | ------: | -------------------------------------------------------- |
| `ModuleCount`                  |      18 | 模块                                                     |
| `SourceDocumentCount`          |      18 | 来源文档描述符                                           |
| `ImportEdgeCount`              |      17 | 导入边                                                   |
| `SourceBytesPerModule`         | 6836398 | 单模块来源记录字节                                       |
| `SourceBytesTotal`             | 8771867 | 编译单元来源记录字节                                     |
| `DeclarationCount`             |   10000 | 来源声明                                                 |
| `TypedAstRecordCount`          |  381284 | 有类型抽象语法树逻辑记录                                 |
| `HirRecordCount`               |  535412 | HIR 逻辑记录                                             |
| `MirRecordCount`               |  395015 | MIR 逻辑记录                                             |
| `LirRecordCount`               |  396669 | LIR 逻辑记录                                             |
| `ReferenceCount`               |   77602 | 有类型来源引用                                           |
| `RelationOccurrenceCount`      |  105967 | 来源多值关系成员出现记录                                 |
| `IdentityFieldOccurrenceCount` |   26333 | 来源标识字段出现记录                                     |
| `SymbolCount`                  |   10000 | 来源符号                                                 |
| `StringItemCount`              |  164951 | 来源字符串项                                             |
| `SingleStringBytes`            |    1024 | 单个通用来源字符串字节                                   |
| `TotalStringBytes`             | 4815544 | 来源字符串总字节                                         |
| `DiagnosticCount`              |      16 | 规范排序后保留的诊断；沿用有界保留策略，不是成功负载包络 |

| 规范路网容量维度         | 登记值 | 计数对象                       |
| ------------------------ | -----: | ------------------------------ |
| `StableEntityCount`      |  10000 | 稳定实体完整逻辑行             |
| `ManeuverGateCount`      |   1784 | 机动门                         |
| `WaitingZoneCount`       |    399 | 等待区                         |
| `CanonicalRelationCount` |  71773 | role 1–32 的规范关系出现记录   |
| `GeometryPointCount`     | 128511 | 规范几何点                     |
| `DivergingBranchCount`   |  14994 | 分流邻接关系行，取分流密集负载 |

| 操作资源维度                     |      登记值 | 政策依据                                                             |
| -------------------------------- | ----------: | -------------------------------------------------------------------- |
| `CompilerControlledLiveBytes`    | 268435456 B | 保留较小宿主预算；直接共享字节编码后，已测全组合内存差异通过         |
| `RetainedCapacityBytes`          |  16777216 B | 独立宿主复用预算；当前零保留实现不能证明该边界的可达性               |
| `PolicyValidationWorkUnits`      |     1000000 | 独立策略访问工作量；按本节登记单位累计，不借用来源关系数             |
| `DivergingBranchSearchEdgeCount` |      200000 | 独立分流搜索工作量；参考路网每行经过 2 至 5 条边，预算约合每行 13 条 |

来源格式硬限制独立执行：身份 ASCII 组件 53 B、道路编辑外部文档身份 53 B、发射
provenance 1–128 B 不归并为通用来源字符串限额。文件暂存与只读映射不计入受控请求字节，
文件路径峰值不能解释为进程总内存上限。

**边界验证。**[常规档边界测试][regular-profile-boundaries]复用正式前端输入，
固定来源准入与 HIR/MIR/LIR 的实际计数。16 个共同准入维度分别验证达到包络的输入在
对应限额下准入、将限额减一时按该维度拒绝；单模块字节、单字符串和三个阶段记录也有
达界成功与超界拒绝验证。16/17 条真实未知引用诊断验证保留数量、规范前缀和截断标记，阶段
或诊断失败后可复用编译器。这些测试没有声称各来源维度可独立增加一条记录：当前前端的
模块与文档一一对应，导入边、实体与引用／字符串也有连带约束，规范维度的早期来源检查
由最终 LIR、LFCA 与 base 的独立两端容量准入再次核对。

采用完整常规档的 256 MiB 操作预算，全组合内存与文件差异均成功，三对象字节一致。再将
预算设为本次内存发射峰值 205581467 B 时同样成功，低一字节按
`CompilerControlledLiveBytes` 拒绝；失败后恢复充足预算可复用同一输出，差异字节一致，
恢复 256 MiB 后 Genesis 发射也成功。文件释放后目录为空。该回归现使用完整常规档，并验证充足容量与工作量政策下的输出字节一致。

MIR 策略检查现使用独立的 `PolicyValidationWorkUnits`，临时表只按实际存储进入内存
预算。来源关系限额保持 105967，十一组输入及身份不相交变体均在完整常规档来源政策下
编译成功。稠密信号及全组合输入按实际工作量达界成功、少一单位拒绝，拒绝后可复用，
两种充足工作量政策生成的三对象字节一致。取消接入仍另行立项。
本组成功输入的最大策略访问工作量为 134783 单位；常规档预算保留 1000000 单位，
该余量属于操作政策，不提高来源关系或规范关系容量。

规范容量登记为 `(10000, 1784, 399, 71773, 128511, 14994)`。六个维度分别验证生产端与公开
消费端的达界成功、少一拒绝；差异 base 单独检查，在零操作内存预算下仍先返回正确一侧的
容量错误，证明拒绝先于索引准入。失败不返回部分结果，文件发射不留下暂存对象，同一编译器
或输出可继续用于后续合法操作。完整成功矩阵使用最终具名配置档，并核对两端统计、固定预期、
来源重排、来源映射密度与正向差异场景。工作量预算和操作字节预算另作独立边界回归。

常规档标识为 `LF-COMP-SINGLE-NETWORK-10K-STABLE-ENTITIES`，百万档标识为
`LF-COMP-SINGLE-NETWORK-1M-STABLE-ENTITIES`；聚合类型为 `CompileProfile`，构造器分别为
`single_network_10k_stable_entities()` 与 `single_network_1m_stable_entities()`。
旧类型与构造器删除，不保留别名。硬件与历史测量基线的 P100 身份不变；配置档身份不进入
可移植制品或修订身份。本次资格不宣称 #1296 的编译管线全部存储已迁入账本。

#296 道路编辑来源按“一模块一个 source buffer/document”执行 `SourceDocumentCount`。

**道路编辑来源最小资源护栏：**道路编辑来源继续执行来源字节、verifier depth/table/
apparent-size、声明/引用/关系/字符串/几何点和总工作集的主要逻辑上限；所有乘加使用 checked arithmetic，候选失败不得提交。`CompilerControlledLiveBytes`
在该入口首先是故意保守的逻辑工作集 ceiling，不宣称仅凭普通 Rust 计数器即可逐字节
约束实际 allocator。`Vec` capacity/扩容共存、`Arc` header/DST padding、HIR/MIR/LIR
阶段精确生命周期、失败诊断与 allocator/P100 证据必须独立测量；这不放宽 schema、
verifier、主要规模上限、失败原子性或 canonical LIR 语义。

#819 将该保守 ceiling 中的道路编辑结构部分按真实存储类型分类：外层声明、嵌套
slice / Box 和临时 authoring 曲线分别计量，内嵌字段不重复当作完整声明预留；具体
生命周期见[道路编辑正式接入][road-editing-entry]。
HIR 冲突阶段的三张有类型查找表分别按 Junction、ManeuverPath 和 ManeuverGate 数量
预留，哈希桶的保守倍率保持不变。此校准不改变任何配置档上限，也不替代 #374 的
完整分配器与生命周期证据。

道路编辑来源的借用预检索引经准入账本授予：每次分配前核对请求容量、平台可表示性
和与既有模块共同存续的总字节数；顺序释放的索引按峰值计入准入账本。预算不足时先
返回预算诊断，预算充足时保留原字段首错顺序，具体规则见
[道路编辑来源的内存边界][road-editing-memory]。

**具名配置档。**下表是全部现行维度。常规档来源值与规范容量取本节登记工作负载的逐维
上包络；操作内存、保留容量与工作量是独立政策。百万档保留已登记规模与来源边界，规范关系
容量取百万档端到端实测值，策略工作量预算为 16000000 单位。百万档的分流邻接关系行数按常规档的
密度取值，分流搜索边数预算为常规档的 100 倍；端到端负载没有分流，不能提供实测值。历史 P100 取数
仅保留为历史证据，原始表见[固定提交][retired-compile-limits]。

| 私有配置字段                             | `LF-COMP-SINGLE-NETWORK-10K-STABLE-ENTITIES` | `LF-COMP-SINGLE-NETWORK-1M-STABLE-ENTITIES` | 边界 | 计数对象 / 单位                                               |
| ---------------------------------------- | -------------------------------------------: | ------------------------------------------: | ---- | ------------------------------------------------------------- |
| `max_module_count`                       |                                           18 |                                       65536 | 来源 | 来源模块                                                      |
| `max_source_document_count`              |                                           18 |                                      196608 | 来源 | 来源文档描述符                                                |
| `max_import_edge_count`                  |                                           17 |                                      262144 | 来源 | 模块导入边                                                    |
| `max_source_bytes_per_module`            |                                      6836398 |                                   536870912 | 来源 | 单个来源模块字节，独立执行入口前检查                          |
| `max_source_bytes_total`                 |                                      8771867 |                                   536870912 | 来源 | 编译单元来源字节                                              |
| `max_declaration_count`                  |                                        10000 |                                     1500000 | 来源 | 来源声明                                                      |
| `max_stable_entity_count`                |                                        10000 |                                     1000000 | 规范 | 最终规范路网的 `CanonicalIdentity` 完整逻辑行                 |
| `max_typed_ast_record_count`             |                                       381284 |                                     8000000 | 来源 | 有类型抽象语法树逻辑记录                                      |
| `max_hir_record_count`                   |                                       535412 |                                     8000000 | 来源 | HIR 逻辑记录                                                  |
| `max_mir_record_count`                   |                                       395015 |                                     8000000 | 来源 | MIR 逻辑记录                                                  |
| `max_lir_record_count`                   |                                       396669 |                                     8000000 | 来源 | LIR 逻辑记录                                                  |
| `max_reference_count`                    |                                        77602 |                                    16000000 | 来源 | 有类型引用                                                    |
| `max_relation_occurrence_count`          |                                       105967 |                                    16000000 | 来源 | 来源声明中的多值关系成员出现记录                              |
| `max_canonical_relation_count`           |                                        71773 |                                     1406986 | 规范 | 规范关系出现记录（role 1–32）；不复制来源侧值，取数见下文     |
| `max_identity_field_occurrence_count`    |                                        26333 |                                     8000000 | 来源 | 标识字段出现记录                                              |
| `max_maneuver_gate_count`                |                                         1784 |                                     1000000 | 规范 | 最终规范路网的机动门                                          |
| `max_waiting_zone_count`                 |                                          399 |                                     1000000 | 规范 | 最终规范路网的等待区                                          |
| `max_geometry_point_count`               |                                       128511 |                                    16000000 | 规范 | 规范几何点记录                                                |
| `max_diverging_branch_count`             |                                        14994 |                                     1500000 | 规范 | 分流邻接关系行                                                |
| `max_symbol_count`                       |                                        10000 |                                     2000000 | 来源 | 符号                                                          |
| `max_string_item_count`                  |                                       164951 |                                     8000000 | 来源 | 驻留字符串项                                                  |
| `max_single_string_bytes`                |                                         1024 |                                        4096 | 来源 | 单个通用驻留语义字符串字节；Identity ASCII 另受 53 字节硬上限 |
| `max_total_string_bytes`                 |                                      4815544 |                                   536870912 | 来源 | 驻留字符串总字节                                              |
| `max_diagnostic_count`                   |                                           16 |                                          16 | 来源 | 规范排序后保留的诊断                                          |
| `max_compiler_controlled_live_bytes`     |                                    268435456 |                                  6442450944 | 操作 | 编译器控制总存续请求字节；不含 file-backed 暂存字节           |
| `max_retained_capacity_bytes`            |                                     16777216 |                                   536870912 | 操作 | 一次编译返回后编译器允许保留的无语义容量字节                  |
| `max_policy_validation_work_units`       |                                      1000000 |                                    16000000 | 操作 | 已登记策略查询、关系访问与扫描单位                            |
| `max_diverging_branch_search_edge_count` |                                       200000 |                                    20000000 | 操作 | 求分流邻接关系时反向可达与分支延伸累计检查的边                |
| `max_conflict_clearance_work_units`      |                                       200000 |                                    20000000 | 操作 | 冲突门净空搜索中的通行段、边、门和搜索帧                      |

常规档 `max_source_document_count = 18` 与登记工作负载的十八个模块一一对应；百万档的
196608 个文档上限独立保留。共同接入在写入文档索引前检查文档总数；`SourceDocumentCount`
不包含模块头或声明，它们分别由 `ModuleCount` / `TypedAstRecordCount` 计数。

`LF-COMP-SINGLE-NETWORK-1M-STABLE-ENTITIES` 是 `10000`/`100000`/`1000000` 三档现实混合稳定静态实体端到端
证据的唯一大型具名配置档。它不表示所有维度都应预分配到上限，也不保证任意理论性一百万
实体组合都可接受；官方现实混合 fixture（固定测试环境）必须在每个维度内完成 official
source → compiler → emission，任一维度超限即配置档未取得一百万资格，不能改用调用方
自定义上限绕过。

配置档维度是失败关闭天花板，不是启动预留；实现仍按实际记录数申请。编译器控制总存续
字节是宿主给出的全局边界：六 GiB 是 16 GiB 主机的失败关闭上限，不是目标常驻量或性能
SLA；官方一百万 fixture 仍须报告资源账本的存续峰值与各阶段工作集峰值。

全部计数字段使用可覆盖 `u32` wire 空间的受检整数，全部 `*Bytes` 字段以 `u64` 表达，
不得截断或 clamp。转换为 `usize` 只允许发生在同时通过配置档上限和目标平台可表示性检查
之后，32-bit target 无法表达请求时必须在分配前失败关闭。

暂存目录发射路径的对象字节写入 sealed closed staged file，不进入编译器控制总存续字节，
不能为满足操作资源预算把三对象物化为 `Box<[u8]>`；内存发射路径的对象字节计入发射账本。
编译器按实际计数 reserve，完成后自动释放超过保留容量字节的容量。

`max_single_string_bytes` 约束进入 Typed AST/HIR/诊断/source-map interner 的单个通用语义
字符串，不约束已经由 source-specific parser 就地拆分且不作为第二份字符串驻留的完整
framing/reference spelling。Identity v1 `Ascii` 字段及其来源侧 namespace/key component
同时受 `FORMAT_HARD_MAX_IDENTITY_ASCII_BYTES = 53` 约束；实现取配置档上限与该格式硬上限
中的较小值，不新增配置档维度或世代。#296 owner-qualified FlatBuffers reference 先受来源 v1
派生的 270-byte wire 上限，再就地解析为最多一个 namespace 与四个 53-byte key
components；每个 component 分别消费 `StringItemCount`，实际 bytes 消费
`TotalStringBytes`，完整 wire spelling 只由 `SourceBytes*` 与 reference occurrence 计量。

单模块来源上限与总来源上限独立登记，常规档分别为 6802754 B 与 8737215 B；
必须分别验证单模块与跨模块累计边界。阶段记录数是实现预算而不是公共数据模型：生产 IR
可以使用不同 Rust 结构，但必须为每个逻辑记录定义可审计计数，且不能用拆分/合并结构
绕过总存续字节上限。上述逐维最大值不是已经测过的“所有维度同时取最大”组合；任意
输入同时逼近多个上限时，`max_compiler_controlled_live_bytes` 仍是最终全局失败边界。

受检维度包括：

- 模块数、导入边数和单模块 / 总来源字节；
- 各有类型抽象语法树、HIR、MIR 和 LIR 表的记录数；
- LIR seal 后的 `CanonicalIdentity` 稳定实体总数；
- 关系、字段字节、来源位置与诊断数；
- 单个驻留字符串 / key component 长度和已驻留字符串总字节数；source-specific 借用
  framing 的完整长度另由其闭合语法上限约束；
- 来源副本、字符串、各阶段表、关系、诊断、暂存区和正在构造的输出共同形成的
  编译器控制总存续内存峰值，以及编译结束后允许保留的内部容量。

同一个不可变 `CompileProfile` 必须贯穿四个受检边界：

1. `SyntheticModuleBuilder` 在字符串、来源位置、声明和规范化调用记录扩容前执行
   单模块上限；
2. `CompilationUnitBuilder` 使用构建器实测且不可由调用方修改的计数，执行模块、
   导入、总来源字节、总驻留字符串、模块/文档索引和模块包装的累计存续上限，并在
   冻结模块图前预检拓扑排序、环检测、规范重排的工作集与总共存峰值；
3. `Compiler` 在每个编译遍分配后继表或工作集前执行 AST/HIR/MIR/LIR、来源关系与诊断
   上限，经编译账本核对总存续内存上限，并在编译成功前按最终 LIR 统计执行规范路网容量；
4. LFCA emitter 在 seal identity 前执行稳定实体上限，对外部 LFCA 字节执行规范路网容量
   准入，并在每个发射编译遍分配前经发射账本核对总存续上限；单对象 exact bytes 由 `FormatLimits`
   与线格式硬上限约束；失败关闭 staged writer，不返回部分 `PortablePublicationCandidate`。

模块已经在更宽上限下构造不表示可以绕过编译单元上限；
`CompilationUnitBuilder::add_synthetic_module` 必须以受检加法重新核对累计计数。
库内受控分配以请求容量字节记账；调用方在进入 API 前自行持有的外部内存不计入编译器
峰值，但复制 / 驻留进编译器后的字节必须计入。各分项均未超限不能替代总存续内存
核对；所有请求容量和累计字节使用受检加法，平台无法表示请求值时必须在分配前失败。
该段描述 #292/#315 既有共同编译器会计目标；#296 道路编辑来源在 #374 完成前按上文
“最小资源护栏 v1”的保守逻辑 ceiling 验收，不把每个 allocator allocation 的精确相等
关系作为道路编辑前端实现前置。

`max_diagnostic_count` 限制保留的诊断记录数，不限制仍可安全检查的诊断候选数。每个
已执行编译遍必须检查其输入中全部可安全判定的候选，并用按第 5.2 节全局规范顺序
比较的有界最小项收集器只保留最小十六项；收集器已满时，规范顺序更小的新候选必须
替换当前最大项，不能因“已收满”提前终止遍历。发现第十七个候选后只设置稳定的
`diagnosticsTruncated` 状态；该状态不额外占用诊断记录。编译结束时把保留项升序
输出，因此结果恰好是全部已检查候选的规范前缀，同时附带截断状态。首版可以用容量
固定为十六的标准库最大堆或语义等价实现，额外空间为常数，不得先物化全部候选。

前一阶段的结构错误仍可按正常失败原子性阻止依赖无效输出的后继编译遍；诊断上限
本身不能成为停止当前可安全遍历的理由，也不要求为收集更多诊断而构造无效阶段。
任一计数无法表示为 `u32` 时在分配后继大区块前失败。测试至少覆盖单项边界、边界
加一、跨模块累计溢出、编译遍计划超出操作资源预算的拒绝、跨多个已执行编译遍产生超过十六个候选且
后发现的较小规范键能够替换已保留项，以及连续三十二次失败后复用同一编译器实例
仍与新实例结果一致。#308 的 16 GiB/24 GiB/60 s 研究停止护栏不进入
`CompileProfile`。

## 6. 合成领域专用语言前端

### 6.1 来源与复现

合成领域专用语言是 Rust 程序化来源，不是交换格式（Interchange Format）。一个
可发布的合成来源模块必须显式提供：

- `authoringNamespaceId`；
- 生成器构建标识；
- 参数与输入摘要；
- 前端版本和选项摘要；
- 调用方随机种子（如果生成过程使用随机性）；
- 来源链。

领域专用语言构建器按规范化调用记录和参数形成可重放的合成来源记录，并由
`SyntheticModuleBuilder::finish` 计算来源内容摘要，调用方不能自报摘要或单独配对
来源模块描述符。首版合成来源记录使用 `frontendVersion` 版本化的确定性长度前缀
编码，精确字节以 `LFSOURCE` 魔数 / 域前缀开头，并对完整记录精确字节计算 SHA-256
形成 #292 已接受的 `sourceContentDigest`；**编码**变化必须提升前端版本并更新已知向量。
合成前端使用 `frontendVersion = 9`，绑定 Identity revision 4 与 LFCA 13。
模块头写两项下限和默认设计车辆的四项上限。走廊、区段、车道边和机动路径按存在标记与四个毫米值记录整组覆盖。
车型输入通过 `laneflow_compiler::profile_set` 独立编制为 LFPS，类型和身份沿用共用登记，不进入合成来源记录、路网 LIR 或 LFSD。
准入后交通一维以整数毫米 / 受检 `f32` SI
写入来源记录，不再写编制 `f64`。它使用 `ParkingFacility`，并把
`virtualCapacity`、有序 virtual entry/exit、`ConflictZone`、`ParticipantStream`、
owner-local conflict passages 与可选 `ConflictZoneRegion` 纳入同一确定性来源记录。
新增记录按稳定实体 identity bytes 与 owner-local 规范序排序；几何、hash iteration、
调用顺序和 worker 数不得影响 exact `LFSOURCE` bytes。
调用机器的绝对路径、墙钟时间和指针地址不进入该记录。
该摘要只服务来源链和重放，不参与实体稳定标识。测试可以使用显式 `test_only`
来源模块头；该能力不得进入发布接口。

领域专用语言构建器的声明方法使用 `#[track_caller]` 或等价宏捕获 Rust 文件、行和
列作为来源位置。#292 已接受的每个来源模块另有调用方提供、与机器路径无关的稳定
`sourceDocumentKey`；该键在整个编译单元内必须唯一，并受 `CompileProfile` 的
`ASCII` 字符集与长度上限约束，重复键在进入诊断排序前失败。
`file!()` 结果只作本地显示和来源链。循环展开的多个声明可以共享调用位置，但诊断
必须同时携带声明的显式稳定键；来源位置、文件路径和展开序号都不得参与标识。

现行逐文档形状在不原地改义上述字段的前提下，使每个 `SyntheticModule`
恰有一个 `SourceDocumentDescriptor`，其 `sourceDocumentDigest` 必须逐字节等于既有
`sourceContentDigest`；再按第 3.3 节从单文档描述符派生模块级
`sourceDocumentSetDigest`。构建器把 `sourceDocumentKey`、摘要和 `LFSOURCE` 精确记录
长度不可分绑定到该描述符；后继多文档官方前端也为每份文档派生独立描述符并沿用
编译单元级唯一性规则；逐文档与文档集两类已知向量锁定该语义。

### 6.2 首批支持矩阵

| 领域           | 支持                                                                                                                                              | 明确拒绝 / 后继                                                                  |
| -------------- | ------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------- |
| 模块           | 稳定命名空间、显式导入、来源链、跨模块有类型引用                                                                                                  | 网络 / 文件系统隐式发现、匿名可发布模块                                          |
| 车道拓扑       | 显式 `laneEdgeKey`、长度、限速、后继关系、自环、合法孤立边                                                                                        | 从坐标或数组位置生成边键                                                         |
| 横断面         | 道路走廊（`RoadCorridor`）、道路区段（`RoadSection`）、编制车道（`AuthoringLane`）、车道组（`LaneGroup`）、设施带（`FacilityBand`）及唯一所有者树 | 动态车道用途、多执行域运行时行为                                                 |
| 路口           | 路口（`Junction`）、通行流向（`Movement`）、机动路径（`ManeuverPath`）、`ConflictZone`、`ParticipantStream`、有序 passage 及共享内部边角色        | `JunctionGroup`、冲突运行时仲裁与通行权策略                                      |
| 机动门与等待区 | 多机动门（`ManeuverGate`）、停止线（`StopLine`）、等待区（`WaitingZone`）                                                                         | 路线出现记录（只在 `register_route`）；等待运行时、`ConflictArbiter`、通行权策略 |
| 信号           | 当前态定时信号组（`SignalGroup`）、信号控制器（`SignalController`）、信号相位（`SignalPhase`）及机动门控制绑定                                    | 感应控制、宿主回调或未冻结的控制器类型                                           |
| 停车           | 停车设施（`ParkingFacility`）、停车位（`ParkingSpace`）、virtual capacity、有序入口 / 出口锚点和静态几何                                          | 运行时预约 / 生命周期策略                                                        |
| 横断面准入     | 参与者类别（`ParticipantClass`）、准入规则（`AccessRule`）、静态继承 / 准入及全部声明类别的策略投影                                               | 把 `ParticipantClass` 当执行域；未实现非机动车 / 行人 / 轨道行为                 |
| 车辆配置       | 在 LFPS 中独立编制道路机动车的跟驰参数、车体几何与类别引用                                                                                        | 把车辆配置提升为所有交通执行域的公共基类                                         |
| 空间           | 显式规范坐标框架（`CanonicalFrame`）、已量化规范 `f32` 折线、可选 `ConflictZoneRegion`、长度 / 连续性校验                                         | 曲线、高程求值、曲线细分（tessellation）和几何文档前端                           |

百万级配置档的聚合几何预算不扩大单个几何原语：每个 `ConflictZoneRegion` ring 固定为
`3..=256` 点，超限必须在 compiler-owned ring 分配和精确自交检查前失败。

领域专用语言必须能表达标识登记表修订 3 的全部 **可构造** 实体种类（kind `1..=23`、
field tag `1..=34` 连续登记）。支持“声明该实体”不表示对应交通运行时
执行域或动态能力已经实现。

### 6.3 前端必须表达的领域

走廊 catalog 是 `examples/data/v0.2-signalized-corridor.catalog.toml`。
编译器正确性使用编译器原生有类型模块。

合成 DSL 与道路编辑前端必须能表达：完整车道拓扑、横断面 /
准入、信号、停车、规范几何，以及单个机动路径的多机动门与等待区。
自环边、合法孤立边和重复边出现记录都不依赖道路区段或路口所有者。路线出现记录不由
编制来源声明（ADR 0029）。

## 7. 标识 v1 首次实现

### 7.1 公共值与独立实现

`laneflow-static-contract` 冻结：

- `StableId128([u8; 16])` 与有类型包装；
- `identityEncodingVersion = 1`；
- `identityRegistryRevision = 4`（kind `1..=24`、tag `1..=35` 连续登记）；
- 实体种类代码 / 英文短名、字段标签代码 / 编码和必需标签序列；
- `LFID` 魔数、文本形态规则和 `BLAKE3` 域分隔字节。

登记表保留 `identityEncodingVersion = 1` 与既有 kind 的 canonical bytes/StableId；
kind 14 / tag 22 使用 `ParkingFacility` / `parkingFacilityKey`，kind 21/23 与 tag 23/30
分别用于 `ConflictZone` / `ParticipantStream`，kind 22 / tag 31 的
`CanonicalFrame` / `canonicalFrameKey` 不变。kind 24 / tag 35 新增
`RightOfWayPolicySet` / `rightOfWayPolicySetKey`，身份字段顺序为 namespace、policy key；
其局部规则、间隙参数和依据不派生独立稳定实体。

`laneflow-compiler` 独立实现：

- 对必需标签的严格校验；
- 规范字节流式编码；
- `BLAKE3-128` 派生；
- `StableId128` 到完整 `CanonicalIdentity` 及其所有者来源位置的登记；
- 父项先于子项的标识闭包。

#292 已提供不复用编译器编码器的 `xtask` / 测试预言机生成和校验已知向量；该
测试 oracle 继续保护标识规范，但不构成 production validator。#299 后发射检查只消费
最终 LFCA/LFSM/LFSD 字节并执行 ADR 0024 冻结的摘要、长度、路网修订和跨对象绑定检查。

规范身份合法性与来源准入分开执行。公开的
`derive_canonical_stable_id_v1(kind, namespace, local_key)` 只处理登记为 namespace
加单一本地键的实体种类，执行 Identity v1 的字段集合、ASCII token 规则和 53 B 硬上限，
不接收 `CompileProfile`。场景绑定和已有修订查询不选择编译规模档。正式前端仍按
`SourceProcessingLimits` 执行来源侧更严格的字符串限额；身份派生成功不表示来源输入
已获准入，也不放宽该限额。两条入口共用 compiler 内部的规范编码实现，独立制品验证
与已知向量预言机保持原有独立边界。

### 7.2 碰撞与重复

- 两个稳定实体声明产生相同完整规范标识元组：
  `DuplicateCanonicalIdentity`；
- 相同 `StableId128` 对应不同完整规范标识元组：
  `IdentityDigestCollision`；
- 未知 / 重复 / 多所有者 / 零所有者在子实体标识派生前失败；
- 不允许追加序号、盐值（salt）、后缀（suffix）或遍历位置修复；
- `XXH3-64/128` 只能作为编译器进程内缓存 / 指纹，命中后比较完整键；
- `XXH64` / `FNV64` 不承担持久标识。

### 7.3 验收

- 修订 3 的每个可构造实体种类至少有一个纳入版本控制的已知向量；
- 缺失、重复、未知、乱序标签和错误字段长度的负向向量；
- 同级重排、无关插入、仅几何编辑的变形测试（Metamorphic Test）；
- `LaneEdge` 覆盖 / 内部角色变化时身份不变，显式替换 / 拆分时使用新键；
- `RoadSection` / `FacilityBand` 的多所有者、零所有者和跨所有者移动测试；
- 编译器编码器与独立预言机的规范字节 / 标识一致；
- 已知向量文件在全部受支持平台逐字节一致。

## 8. 诊断与来源位置

`DiagnosticBundle` 的规范判断依据是稳定诊断代码、严重程度、有类型载荷和来源位置，
不是渲染后的自然语言字符串。首版至少包含：

- 模块、导入、命名空间、符号、引用和单位；
- 重复、未知、多重归属和无所有者；
- 标识编码和摘要碰撞；
- 拓扑、几何、长度和覆盖关系；
- 信号、机动门、等待区、停车和准入；
- 有类型逻辑序号、资源上限和诊断截断。

一个诊断可以有一个主要来源位置和多个关联来源位置。跨模块重复、所有者冲突和引用
错误必须同时指向声明与冲突来源。中文渲染是规范说明；英文辅助渲染不能改变诊断代码
或有类型载荷语义。

公共来源位置是闭合和类型 `SourceLocation`：`Text(SourceSpan)` 保留
“`sourceDocumentKey`、起始行/列、结束行/列”的现有受检 `u32` 表示；
`RoadEditing(RoadEditingSourceLocation)` 使用 module/document、稳定声明或 owner-local
subject、由 1..=4 个已知 table field / struct member / union variant step 形成的闭合叶
property path，以及可选 interned canvas selection。只有 FlatBuffers 结构损坏可以携带
已证明在输入内的 byte range 和物理 vector fallback；领域诊断不得伪造行列或依赖数组
位置。精确类型、规范顺序和资源计量由
`road-editing-source-and-geometry-frontend.md` §9.7 冻结。

#292 已接受的 `sourceDocumentKey` 仍是编译单元内显式、稳定、与机器路径无关的 ASCII
键；合成领域专用语言使用该键、调用位置和声明的显式稳定键，文本前端使用真实文本
范围，道路编辑来源使用有类型实体/属性位置。宿主路径只服务显示和来源链，不参与
规范标识、规范排序、可移植规范制品或语义差异。

每个位置的文档键必须存在于所属逻辑模块的文档描述符集，并解析
为独立来源文档序号；来源模块序号不能替代或推导文档序号。该多文档解析规则已经由
跨文档来源映射测试证明。

## 10. 容器、依赖与性能选择

### 10.1 已冻结选择

- 有类型抽象语法树、HIR 和 MIR 使用自有、仅追加的 `Vec<T>` 有类型区块分配器；不
  需要删除或代次，因此不使用 `slotmap` 一类代次槽位；
- 区块分配器插入时完成受检的 `u32` 转换，LIR 冻结为连续不可变表；
- 规范顺序保存为显式 `Vec` / 区间，查找表不拥有迭代顺序；
- 标识摘要使用直接依赖 `blake3`；
- 本议题不引入归档框架、零复制框架、增量数据库或并行框架。

这些选择不排除后继在有证据时加入并行 / 增量实现；它们禁止为了“将来可能需要”先
把代次、锁、特征对象或目标应用二进制接口塞进每个记录。

这里的“已冻结”不绕过 ADR 0020 的独立实现基准要求。自有 `Vec<T>` 区块分配器是
不增加第三方区块分配库的标准库基线，仍须在 #292 工作负载中报告分配、峰值内存和
缓存局部性；若不能满足 G1 冻结的预算，应回到 G1 重开选择。直接依赖 `blake3` 是
实现标识 v1 已接受的 BLAKE3-128 算法，不是用基准重新选择持久标识算法；该依赖仍须
完成 MSRV、许可证、维护、安全和依赖树审计。

### 10.2 #308 历史研究结论与现行容器选择

#308 的三十条历史候选比较没有得到可重复改善：二十五条处于噪声范围内，一条证据不足，
四条为可重复回退。因此现行实现不新增 `xxhash-rust`、`hashbrown` 或 `indexmap`
生产依赖，并采用：

- 调用方可控的命名空间、符号和文档键使用标准库随机种子 `HashMap`，完整键相等是
  正确性条件；
- 规范输出顺序使用显式 `Vec` 排序；冻结后只读、且实际查找占优的内部表可以使用
  排序 `Vec` + 二分查找，但不得改变规范顺序；
- 持久 `StableId128` 继续使用身份 v1 已接受的 BLAKE3-128；它不参与内部容器竞选；
- `XXH3`、XXH64、FNV-1a64 与确定性桶/基数排序均不作为首版默认实现。

真实生产实现只需与标准库基线比较，不强制重跑 #308 的完整候选矩阵。只有实现无法满足
现行预算，或新候选会改变公共接口、确定性语义、拒绝服务边界或依赖方向时，才携带精确
分层证据重新进入设计。纯私有、依赖中立且不改变预算的等价优化可在常规审阅中处理。
新增依赖仍须记录最低支持 Rust 版本（Minimum Supported Rust
Version，MSRV）与 workspace MSRV 的关系、许可证、维护状态、安全记录和依赖树。

### 10.3 并行与增量

#292 不以小型合成场景编译的虚假加速比冻结并行框架。只有满足以下条件才新增生产
并行：

- 在冻结的大型编译器工作负载上有稳定、可复现的墙钟时延收益；
- 单线程和并行 LIR 语义摘要完全一致；
- 后继可移植规范制品可用后必须逐字节一致；
- 峰值内存、任务调度和合并成本同时报告；
- 并行编译遍不把工作线程 / 分片身份写入诊断或输出。

增量能力同样必须以干净编译为预言机；缓存未命中 / 命中只影响复用，不改变诊断、
LIR 或后继制品。

### 10.4 共同接入性能与验证边界

共同接入不进入交通运行时（Traffic Runtime）固定步进热路径，但仍不能以“离线”作为重复
工作和无界内存的豁免。性能证据必须在同一 P100 机器、相同发布配置（release）和相同
`LF-COMP-P100-PRODUCTION-R0-v1` 五级工作负载上形成基线/候选（base/candidate）配对证据：

- 既有 `Compiler::compile` 计时边界继续覆盖完整 HIR→MIR→LIR→源映射管线，确认共同
  表示没有引入记录级分派或额外转换；
- 新增接入边界样本只计时“已完成前端构造的具体模块 → `add_*_module` → `build`”，
  模块来源编码与声明构造在停表外，避免把不同前端解析成本归给共同接入；
- 前端 `finish` 另以计数证明每份原始文档只执行一次 SHA-256；文档集摘要只扫描按键排序后的紧凑
  描述符，`SourceDocumentCount` 只增加常数次候选累计/比较，不允许再次扫描原始载荷；
- 逐文档来源记录只进入冷的源映射伴随数据；重复来源字符串可以共享驻留，文档只保留
  紧凑引用。基线/候选必须分别报告构建器存续、成功结果存续、冻结 scratch、准入控制峰值
  和来源记录字符串字节，不能用成功结果存续冒充准入峰值；且不得把宿主
  路径、来源声明或来源表序号写入 LIR 语义摘要、稳定标识或文档集摘要；
- 每级至少 1 次预热和 7 次正式样本，报告中位数、中位数绝对偏差（Median Absolute
  Deviation，MAD）、编译器控制峰值字节和保留容量；不因本次私有重构另立城市容量或
  产品服务等级协议（Service-level Agreement，SLA）；
- 基线/候选的 LIR 语义指纹、规范模块顺序、来源位置、源映射和诊断必须语义等价；既有 Synthetic
  `sourceContentDigest` 必须逐项等于候选单文档的 `sourceDocumentDigest`，新增文档集摘要则必须匹配
  独立 v1 聚合预言机，不能要求它与单文档摘要相等。任何可重复时延或内存回退都必须定位到具体阶段并
  修复，或携带事实回到 G1；
  预期的来源记录在 `finish` 后释放若形成内存改善，也必须由阶段生命周期计数证明，
  不能只看进程噪声。

自动化验证至少覆盖：现有合成来源公共 API；加入顺序变形；命名空间/来源文档
冲突与共同接入适用的全部 `CompileProfile` 维度；一个逻辑模块保留三个来源文档、其中一个文档无声明、
声明/关系位置分别指向不同文档且源映射精确保留；三个文档拥有可区分的来源记录且原始字节释放后仍可
查询；文档序号不从模块序号推导；接入失败后构建器不污染；
未知导入与循环；测试专用第二种官方封装复用同一私有接入而不复制检查；重复性 / 变形测试；
公开面不存在通用模块/特征构造入口；compile-fail 测试证明调用方不能构造或重配模块
摘要、描述符、来源记录和位置。测试专用封装不成为生产 `SourceLanguage` 或
第三方兼容承诺。

#315 的自动化验证继续覆盖共同多文档接入、来源记录、失败原子性、资源计数和规范顺序。
#297 原 current 严格导入、位置表、跨 crate 导入器与三文档资源配置验证已经取消，不再
作为共同接入的后继验收项。
## 11. 测试、工作负载与基准

### 11.1 正确性测试

- 每个编译遍的正向、首错误和多错误稳定排序；
- 成功路径保留警告 / 提示，错误路径不返回部分 LIR 或部分源映射输入；
- 模块、导入和引用循环；
- 来源模块描述符由构建器派生、`sourceContentDigest` 已知向量、重复
  `sourceDocumentKey`；
- 表、区间、有类型逻辑序号、模块 / 编译单元累计资源上限和资源账本准入边界；
- 每个具名配置档的全部维度已知向量；稳定实体、编译器控制总存续内存（含发射账本）与
  retained capacity 在上限值成功、`+1` 时于返回部分候选前稳定失败；
- 第 5.3 节的配置档校验与资格验证：整数与平台可表示性；`LF-COMP-SINGLE-NETWORK-10K-STABLE-ENTITIES` 的可成功规模、两侧统计
  一致、诊断保留失败路径、差异发射验收场景与账本一致性在常规 CI 中通过；规范路网容量
  准入在建立索引前拒绝超限 base；
- `10000`/`100000`/`1000000` 现实混合 official source 使用同一大型配置档贯通 compiler 与
  file-backed emission；记录实际计数、exact bytes、retained/scratch/peak memory，并证明
  实现按实际计数增长而非按配置档 ceiling 预分配；
- 标识 v1 已知向量和变形测试；
- 声明置换与无关插入；
- 属性测试（Property Testing）：有效所有者树、路线 / 路径序列和平面区间往返
  一致性；
- 模糊测试（Fuzz Testing）边界：合成领域专用语言构造接口、包内有类型抽象语法树
  接收器、标识字段、来源模块图和编译资源上限；
- Runtime / 空间层不依赖编译器的依赖图检查（`xtask` 运行时架构检查）；
- 以编译失败测试（Compile-fail Test）证明未验证阶段无法调用编译发射器，以及调用方
  不能构造描述符 / 模块错配。

`SourceDocumentDescriptor`、逐文档/文档集摘要已知向量和一模块多文档独立源映射测试
属于第 10.4 节的附加验证，不替代上述通用正确性测试矩阵。

测试构造复用只合并语义一致的正式前端、编译和受检修订装配步骤；行为断言、
独立身份/字节预期、容量和失败边界仍由各测试拥有。优先使用包内 support；不能以
越过包根的源码加载或把无关生成器塞入其他测试支持包实现跨包复用。编译器混合资源
负载与运行时认证负载的策略集、填充实体和安装要求不同，不因共享祖先模板就当作
同一工作负载。复用不得改变规模、来源含义、计量区间或输出存续；涉及来源位置的迁移
必须检查 LFSM 与冻结向量，不能通过重生成冻结字节消除差异。

### 11.2 编译器工作负载

编译器工作负载只按编制 / 中间表示对象计数，不使用车辆、交通参与单元或
`Agent` 数量。当前固定样例、编译器校准规模（Compiler Calibration Scale）与
编译器压力规模（Compiler Stress Scale）承担不同证据职责：

| 工作负载标识符             | 证据角色        | 目的                                           | 主要计数对象                         |
| -------------------------- | --------------- | ---------------------------------------------- | ------------------------------------ |
| `LF-COMP-ID-v1`            | 合成校准 / 压力 | 标识 v1 全部实体种类 / 标签与父项闭包          | 模块、稳定实体、标识字段 / 字节      |
| `LF-COMP-CORRIDOR-v1`      | 合成校准 / 压力 | 线性走廊、信号 / 停车 / 横断面扩展             | 边、关系、路线、信号状态、几何点     |
| `LF-COMP-JUNCTION-GRID-v1` | 合成校准 / 压力 | 密集路口、路径 / 机动门 / 等待区出现记录与索引 | 路口、路径、机动门、等待区、出现记录 |

| 工作负载 | 模块图配置档       | 基础规模 `B` | 正式五级规模      | 校准规模 | 压力规模 |
| -------- | ------------------ | -----------: | ----------------- | -------: | -------: |
| 标识     | 宽星形 / 深链形    |           32 | 32/64/128/256/512 |      128 |      256 |
| 标识     | 共享汇入有向无环图 |           32 | 32/64/128/256/512 |      256 |      512 |
| 走廊     | 三种配置档         |            1 | 1/2/4/8/16        |        8 |       16 |
| 路口网格 | 三种配置档         |            4 | 4/8/16/32/64      |       32 |       64 |

回归默认只运行基础、校准和压力三级；完整五级阶梯只在预算重校准或性能原因分析时运行。
合成规模不是中国特色城市工作负载、产品容量、运行时交通参与单元规模或最低硬件认证。

每次报告至少包含：

- 输入模块 / 来源字节和各阶段记录数；
- 每个编译遍的墙钟时延与总编译时延；
- 分配次数、峰值字节数和每阶段保留字节数；
- 标识编码 / 哈希、符号解析、排序和出现记录预计算的分项成本；
- 冷实例编译（Cold-instance Compile）和稳定容量复用编译（Stable-capacity Reuse
  Compile）；
- 输出 LIR 表 / 关系 / 标识字段字节数；
- 失败输入在限制边界的最大工作量。

### 11.3 历史 #308 证据与首轮性能门槛

本节保存 #292 原 G1 的研究输入和判定方法。第 11.4 节确认其生产适用性缺口后，第
11.5 节的 append-only G1 修订已经取代其“产品通过门槛”角色；本节数值现只作容量
估算和实现选型输入。

#308 已完成 G4。其原始测量、机器可读 Evidence 与报告冻结了研究替身的 P100 同机
R0 研究基线；产品负责人另行把同一台 `LF-P100-REF-01` 物理机器选定为目标产品推荐参考
机型。硬件选择不把历史 R0 自动升级为产品通过，但允许 #292 在同一物理基准上建立
首轮生产门槛。该门槛标识符为 `LF-COMP-P100-R0-v1`。

`LF-COMP-P100-R0-v1` 只消费校准规模与压力规模的 126 条精确预算建议。自然身份是
`(workloadId, graphProfile, n, sampleKind, binaryMode, metric)`；每个生产基准样本必须
逐项查找 G4 提交中 `v0.10-compiler-budget-calibration-evidence.json` 相同自然身份的
`results.budgetRecommendations[]`，不得用跨工作负载平均值掩盖单项回退。下表仅给出
便于人工审阅的逐等级最大值，不能替代机器可读逐项门槛：

| 等级 | 冷实例墙钟 ns | 复用墙钟 ns | 冷实例存续峰值 B | 复用存续峰值 B | 保留容量 B | 完整进程私有内存 B |
| ---- | ------------: | ----------: | ---------------: | -------------: | ---------: | -----------------: |
| 校准 |      30986300 |    21751700 |         18752072 |       21650640 |   18477896 |           56187294 |
| 压力 |      49878400 |    45679900 |         37474040 |       43269120 |   36925688 |          100798860 |

在 P100 上执行生产干净单工作线程编译时遵循以下判定：

1. 使用第 11.2 节相同生成规则、模块图、规模、冷实例 / 稳定容量复用边界与计时边界；
2. 语义正确性先于性能，生产 LIR 摘要不能与研究摘要直接比较，必须由编译器原生
   workload 和独立预言机证明；
3. 校准 / 压力规模的每个适用性能分层不得超过对应 R0 建议；完整进程私有内存只能按
   完整进程样本比较，不能拆成冷实例 / 复用值；
4. 首次生产实现增加必要语义后若超出任一门槛，结果不是实现失败的永久结论，也不得
   静默放宽；必须提交精确分层、必要语义差额与优化判断，回到 G1 冻结新修订预算；
5. 后续优化以首次通过的生产提交另建生产基线，不能继续把研究替身冒充产品预言机。

墙钟门槛已经包含 `26302/22185` 的全局重复性包络；存续峰值和保留容量包络为 `1/1`，
完整进程私有内存包络为 `1241/559`，不得再次乘包络。#308 没有保留可用于决策的增长
斜率，因此 #292 不伪造斜率预算；三级日常回归与五级原因分析已经给出足够的非线性
监测边界。玩家在线编辑停顿、最低/替代硬件、中国特色城市工作负载、增量/并行编译、
可移植制品发射和共享静态路网构建仍不在本门槛内。

研究停止护栏只保护研究机器，不进入生产门槛。不得把运行时交通参与单元规模、多世界
吞吐或研究替身的进程数量换算成编译器产品容量。预算来源、计数对象、单位、P100
硬件身份与证据提交必须保留可追溯性。

### 11.4 历史实现核对发现的门槛适用性缺口

历史实现把 `compiler-calibration-workloads-v1.json` 逐项映射到真实生产语义时确认：第 11.3
节冻结的“相同生成规则 + 相同自然身份”目前不可成立，因而尚不能产生诚实的 126 条
生产通过记录。精确差额是：

- `LF-COMP-ID-v1` 每工作负载单元只登记 1 条 `LaneEdge`，同时登记
  `ManeuverPath`、`ManeuverGate` 和 `WaitingZone`。生产语义中的完整机动路径必须同时
  表达入口边、内部边和出口边；同一条边不能兼任边界与内部角色，因此该抽象记录组合
  不能降为合法 `Synthetic DSL`；
- 模块图配置档的 `crossModuleReferences` 是研究阶段的独立抽象记录。生产前端
  （frontend）
  只有由具体领域声明拥有的有类型引用；为凑齐该记录而新增未登记种类的声明会改变
  声明数、关系数和实际编译工作，不能继续使用原自然身份；
- #308 的阶段记录、受控分配和保留容量来自研究替身模型，不是生产
  `typed AST → HIR → MIR → Canonical LIR` 的观测值。把两者按同名指标直接判定会违反
  第 11.3 节“研究替身不得冒充产品预言机”的边界。

因此，`LF-COMP-P100-R0-v1` 仍是资源上限与实现选型的历史研究输入，不是现行产品通过
结论。当时从以下两种方案中选择后才建立规模扩展生产基线：

1. 修订三项生产工作负载，使每个规模都能构造完整合法领域语义，并以新工作负载修订
   重新测量生产门槛；
2. 将 #308 明确降为不作验收的容量估算输入，另以真实产品场景和生产编译管线建立首轮
   基线。

不得通过忽略不适用分层、复用原自然身份或只测两个固定样例来伪造生产性能通过。

### 11.5 首轮生产基线

历史性能证据边界修订选择第 11.4 节方案 2：`LF-COMP-P100-R0-v1` 保留为非验收容量估算输入，真实生产
`Compiler::compile` 使用 `LF-COMP-P100-PRODUCTION-R0-v1` 形成首轮描述性基线。

工作负载 `LF-COMP-PRODUCTION-CORRIDOR-v1` 把完整信号化走廊 Traffic + Spatial 样例
复制到独立命名空间。首次试运行证明第 6 份走廊会让 `SourceBytesTotal=560374` 超过
`LF-COMP-P100-INITIAL-v1` 的 `542741` 字节上限；历史规模阶梯更正因而冻结 1、2、3、4、
5 份完整走廊，不放宽资源配置档。

P100 正式测量对每级执行 1 次预热和 7 次正式样本；输入构造在停表外，唯一计时区只
覆盖 `Compiler::compile`。全部 35 个样本成功且同级语义指纹一致；1→5 份走廊的墙钟
中位数为 2.2446→11.3253 ms，含源映射冻结的全管线编译器控制峰值为
642529→3211621 字节，保留容量恒为 0。完整紧凑证据与环境边界见固定提交中的
[基线正本与配对 JSON][production-baseline]（#1382 已从当前树退役）。
该结果成为后继同机生产回退对照，不是产品 SLA、城市容量或 #298 制品发射预算。

[calibration-workloads]: https://github.com/illusion-tech/laneflow/blob/de4cd460a96415cafbd811141568b81f74d73534/docs/reference/compiler-calibration-workloads-v1.json
[retired-baselines-tree]: https://github.com/illusion-tech/laneflow/tree/3f80b65f3fee19cd6085fc0d8be8f58b7a14d551/docs/reference
[production-baseline]: https://github.com/illusion-tech/laneflow/blob/3f80b65f3fee19cd6085fc0d8be8f58b7a14d551/docs/reference/v0.10-compiler-production-baseline.md
[regular-profile-workloads]: ../../crates/laneflow-compiler/src/regular_profile_tests/workloads.rs
[regular-profile-boundaries]: ../../crates/laneflow-compiler/src/regular_profile_tests.rs
[regular-profile-allocations]: ../../crates/laneflow-compiler/src/regular_profile_tests/allocations.rs
[calibration-report]: https://github.com/illusion-tech/laneflow/blob/de4cd460a96415cafbd811141568b81f74d73534/docs/reference/v0.10-compiler-budget-calibration-report.md
[calibration-evidence]: https://github.com/illusion-tech/laneflow/blob/de4cd460a96415cafbd811141568b81f74d73534/docs/reference/v0.10-compiler-budget-calibration-evidence.json
[calibration-raw]: https://github.com/illusion-tech/laneflow/blob/de4cd460a96415cafbd811141568b81f74d73534/docs/reference/v0.10-compiler-budget-calibration-raw.json
[adr-0033]: ../adr/0033-digest-role-and-algorithm-selection-authority.md
[portable-artifact]: portable-canonical-artifact.md
[road-editing-schema]: ../../schemas/road-editing/v12/README.md
[road-editing-entry]: road-editing-source-and-geometry-frontend.md#97-来源位置与公共入口
[road-editing-memory]: road-editing-source-and-geometry-frontend.md#96-不可信输入与内存边界
[adr-0035]: ../adr/0035-compile-limits-and-resource-ledger.md
[resource-ledger]: compiler-resource-ledger.md
[role-registry]: portable-canonical-artifact.md#43-完整-sourcerelationrole-登记
[retired-compile-limits]: https://github.com/illusion-tech/laneflow/blob/4b8ebec405c56fc9ac3d213f53788255a131cac4/docs/design/compiler-foundation.md#53-编译资源上限
[diverging-leader]: vehicle-following.md#diverging-leader
[diverging-branch-format]: portable-canonical-artifact.md#diverging-branch-format
