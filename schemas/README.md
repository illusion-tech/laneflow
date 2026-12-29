# LaneFlow Schema Source

本目录保存道路编辑和运行时快照的 schema 源文件。它们不是对外发布的公共契约。
[ADR 0026][adr-0026] 已取消公共 retrieval、永久 URL
与历史 schema 保留义务。

## 当前内部 source

Traffic v0.10、Spatial v0.1 与 Scenario Manifest v0.1 JSON Schema 已随 #301 删除，
不再作为仓库内部 loader、测试或 authoring 契约。

| Family           | Current source                                                      | 状态                                      |
| ---------------- | ------------------------------------------------------------------- | ----------------------------------------- |
| Road Editing     | [`road-editing/v12/road-editing.fbs`][road-editing-fbs]             | 生产 compiler 来源；`format_version = 12` |
| Runtime Snapshot | [`runtime-snapshot/v11/runtime-snapshot.fbs`][runtime-snapshot-fbs] | 生产快照容器；`format_version = 11`       |

字段级领域语义见各家族 README。两个家族都使用 size-prefixed FlatBuffers，不是
JSON Schema。Road Editing 用 `LFRE` file identifier，现行 `format_version = 12`；
其它版本的 LFRE buffer 由读取器失败关闭，历史 schema 以 git 为准，不作为
生产入口。Runtime Snapshot 用 `LFRS` file identifier，现行 `format_version = 11`。

[参与者配置集 LFPS][profile-set] 使用可移植规范制品的分块节格式。车型在世界安装时与道路绑定，LFRE 中只保存道路的设计车辆约束。

Traffic v0.2–v0.10 历史 schema 已从当前树删除。当时验证流水账只保留在 git 历史
与对应 Issue 中，不构成现行发布义务。

## Runtime 边界

Runtime、Adapter 与 hermetic runtime tests 不联网解析 `$id` / `$schema`。current
JSON 不再安装可运行交通世界，也不再作为仓库内部 schema source。

[profile-set]: ../docs/design/participant-profile-set.md
[adr-0026]: ../docs/adr/0026-merge-governance-rebuild.md
[road-editing-fbs]: road-editing/v12/road-editing.fbs
[runtime-snapshot-fbs]: runtime-snapshot/v11/runtime-snapshot.fbs
