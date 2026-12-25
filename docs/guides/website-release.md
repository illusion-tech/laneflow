+++
schema_version = 1
id = "guides-website-release"
kind = "guide"
status = "active"
revised_date = "2026-12-25"
summary = "指导维护者发布与回退官网，以及处理结果不明的部署。"
scope = "官网发布工作流的首次设置、发布、回退与故障处理。"
applicability = "#applicability"
issues = ["https://github.com/illusion-tech/laneflow/issues/1580"]
related = ["design-website", "governance-dependency-security"]
+++

# 发布与回退官网

<a id="applicability"></a>
## 适用边界与依据

本文供有仓库写权限的维护者操作官网的发布工作流。规则与理由见[对外网站设计][website]第 9 节，
网站的构建与本地预览见[站点说明][site-readme]。

合入 `main` 不会改变线上网站。每次发布都由维护者发起并审批，留下一条编号递增的[发布记录][records]。

## 首次设置

在仓库设置中完成以下三项。没有设置审批人时，工作流会在写入记录之前拒绝。

1. **Pages**：来源选择 GitHub Actions。
2. **环境 `site-release`**：设置审批人，部署分支只允许 `main`，不允许管理员跳过保护规则。它用于审批与
   保存发布记录。
3. **环境 `github-pages`**：部署分支只允许 `main`，不设审批人。

域名按[设计][website]第 9.4 节的顺序启用。页面使用从域名根开始的路径，因此启用域名之前，默认地址
`https://illusion-tech.github.io/laneflow/` 上的样式、链接与演示不可用，但可以核对其中的 `identity.json`。

## 发布

1. 在 Actions 中打开 [Site release][workflow]，从 `main` 运行。`commit` 留空时发布 `main` 的最新提交；要发布
   较早的提交，填写完整的提交 ID。它须是线上版本之后的提交，首次发布时须已包含这个工作流。
2. 构建与核对完成后，运行停在审批。运行摘要列出源码提交、与线上版本的差异，以及制品摘要。需要时先删除
   本地的 `site/dist/`，再取回制品，`<运行>` 是该次运行的 ID：

   ```bash
   gh run download <运行> --name github-pages --dir target/release
   mkdir -p site/dist
   tar --extract --file target/release/artifact.tar --directory site/dist
   ```

   之后在 `site/` 中执行 `npm run preview` 查看。

3. 批准后自动部署并写入结果。核对页脚的提交，或打开线上的 `/identity.json`。GitHub Pages 有 10 分钟缓存。

不需要的请求直接拒绝审批，不会留下记录。审批超过 30 天自动失败。

中途失败时重新发起请求，不要重新运行：重新运行会沿用发起时的核对规则与以前的审批，因此会被拒绝。例外是
结果不明的部署，见最后一节。

## 回退

运行同一个工作流，填写 `rollback_to`（目标记录的编号）与 `reason`，`commit` 留空，之后同样需要审批。

当时的制品保留 30 天，在此期间直接取回并按现行规则重新核对；过期后自动从目标记录的提交重新构建。取回的
制品没有通过现行核对时，勾选 `rebuild` 重新发起。重新构建也要通过同样的核对，例如旧提交的依赖后来发现
高危漏洞，或页面中仍是以前的域名，就不能再发布。这时回退到另一条能通过核对的记录，或在 `main` 上修复后
发布新的提交。

回退后要发布修复，直接发布包含修复的新提交。

## 请求被拒绝

| 提示                           | 处理                                                                           |
| ------------------------------ | ------------------------------------------------------------------------------ |
| 这次请求已经过时               | 等待审批期间有了新的发布，或有部署被放弃。重新发起请求                         |
| 重新运行的请求不能发布         | 重新发起请求                                                                   |
| 还没有发布工作流               | 选择加入它之后的提交                                                           |
| `Publish` 在排队时被取消       | 被后来的请求取代，没有部署，也没有记录。重新发起                               |
| 不是它之后的提交               | 普通发布不能回到较早的提交。发起回退                                           |
| 没有 `site-release` 环境的审批 | 按首次设置检查这个环境                                                         |
| 记录停在“部署中”               | 等它的运行结束。结束后仍是“部署中”，按下一节处理                               |
| 制品摘要或身份与记录不同       | 制品在审批后变了，没有部署。查明原因再重新发起；记录仍是“部署中”时按下一节处理 |

## 处理结果不明的部署

部署超时、被取消或运行中断时，不能确定线上内容是否已经改变。记录会保留“部署中”，此后所有请求都被拒绝。这时不必
判断上一次是否生效，把同一份制品再部署一次即可：

1. 从提示中的链接打开这条记录的运行，等它结束。
2. 单独重新运行 `Deploy`，`Record result` 会随后执行。如果 `Deploy` 已经成功，只有 `Record result` 失败，
   重新运行后者即可。不要重新运行其他 job 或整个运行：它们会被拒绝，之后 `Deploy` 也不能再重新运行。
3. 仍然失败时，记录不变。按日志排除原因，再重新运行 `Deploy`。例如 GitHub Pages 还在处理上一次部署，就过
   一会儿再试。

以下情况不能重新运行，由维护者写入结果：

- 第一次运行的 `Record start` 没有成功，而记录已经写入。部署没有开始，线上内容没有改变，写入 `failure`，再
  重新发起请求。
- 运行已超过 30 天，误重新运行了其他 job，或这份制品始终无法部署。放弃这次部署，写入 `error`，并立即重新
  发布或回退。在那次发布成功之前，线上内容仍不能确定，因此之前等待审批的请求都会失效，普通发布也不能早于
  被放弃的提交。

先读取最近一条记录，确认 `run` 是这次运行，再写入它的结果：

```bash
gh api 'repos/illusion-tech/laneflow/deployments?environment=site-release&per_page=1' \
  --jq '.[0] | {id, number: .payload.number, run: .payload.run}'
gh api --method POST repos/illusion-tech/laneflow/deployments/<ID>/statuses \
  -f state=<failure 或 error> -F auto_inactive=false
```

不要删除记录：编号与当前版本都从它们得出。

[website]: ../design/website.md
[site-readme]: ../../site/README.md
[records]: https://github.com/illusion-tech/laneflow/deployments/site-release
[workflow]: https://github.com/illusion-tech/laneflow/actions/workflows/site-release.yml
