+++
schema_version = 1
id = "guides-website-release"
kind = "guide"
status = "active"
revised_date = "2026-12-25"
summary = "指导维护者发布与回退官网，以及处理结果不明的发布记录。"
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

中途失败时重新发起请求，不要重新运行：重新运行会沿用发起时的核对规则与以前的审批，因此不能发布。只有
`Record result` 可以单独重新运行，见最后一节。

## 回退

运行同一个工作流，填写 `rollback_to`（目标记录的编号）与 `reason`，`commit` 留空，之后同样需要审批。

当时的制品保留 30 天，在此期间直接取回并按现行规则重新核对；过期后自动从目标记录的提交重新构建。取回的
制品没有通过现行核对时，勾选 `rebuild` 重新发起。重新构建也要通过同样的核对，例如旧提交的依赖后来发现
高危漏洞，就不能再发布。这时回退到另一条能通过核对的记录，或在 `main` 上修复后发布新的提交。

回退后要发布修复，直接发布包含修复的新提交。

## 请求被拒绝

| 提示                           | 处理                                                                 |
| ------------------------------ | -------------------------------------------------------------------- |
| 这次请求已经过时               | 等待审批期间有了新的发布。重新发起请求，不要重新运行旧的             |
| 重新运行的请求不能发布         | 重新发起请求                                                         |
| 还没有发布工作流               | 选择加入它之后的提交                                                 |
| `Publish` 在排队时被取消       | 被后来的请求取代，没有部署，也没有记录。重新发起                     |
| 不是它之后的提交               | 普通发布不能回到较早的提交。发起回退                                 |
| 没有 `site-release` 环境的审批 | 按首次设置检查这个环境                                               |
| 记录停在“部署中”，结果不明     | 按下一节补全                                                         |
| 制品摘要或身份与记录不同       | 没有部署，记录已标为失败。制品在审批后发生了变化，查明原因再重新发起 |

## 补全结果不明的记录

部署超时、被取消或运行中断时，不能确定线上内容是否已经改变。记录会保留“部署中”，此后所有请求都被拒绝，直到
维护者写入结果：`success` 表示部署已经生效，`failure` 表示这次请求没有改变线上内容。

1. 如果只有 `Record result` 失败，部署本身已经完成，单独重新运行这个 job 即可。
2. 否则查看这条记录。`new` 是它的内容，`old` 是在它之前的线上版本，首次发布时为 `null`：

   ```bash
   gh api 'repos/illusion-tech/laneflow/deployments?environment=site-release&per_page=1' \
     --jq '.[0] | {id, run: .payload.run, old: .payload.request.baseline,
       new: {identity: .payload.request.identity, digest: .payload.digest}}'
   ```

   两者的 `digest` 相同时，例如连续两次回退到同一条记录，无法分辨部署是否生效，但线上内容都没有改变，因此结果是
   `failure`，直接到第 5 步。

3. 确认 GitHub Pages 已经处理完，`<运行>` 是上面的 `run`：

   ```bash
   commit="$(gh run view <运行> --repo illusion-tech/laneflow --json headSha --jq .headSha)"
   gh api "repos/illusion-tech/laneflow/pages/deployments/$commit" --jq .status
   ```

   返回 `succeed` 表示部署完成，`deployment_failed`、`deployment_content_failed`、`deployment_cancelled` 或
   `deployment_lost` 表示部署没有成功，HTTP 404 表示没有创建部署。其他状态是仍在处理，过一会儿再查。

   GitHub Pages 用工作流所在的 `main` 提交标识部署，`main` 没有变化时，几次请求共用一个状态。因此这一步只确认
   处理已经结束，结果由下一步决定。

4. 等待 10 分钟，让缓存过期，再读取线上的身份。地址取自 Pages 设置，启用域名前后都适用：

   ```bash
   site="$(gh api repos/illusion-tech/laneflow/pages --jq .html_url)"
   curl --fail --silent --show-error --location "${site%/}/identity.json"
   ```

   - 与 `new` 的身份相同，结果是 `success`；与 `old` 的身份相同，结果是 `failure`。
   - `new` 与 `old` 的身份相同而摘要不同时，`identity.json` 不能区分，改为比较两份制品中内容不同的文件。
   - 读取失败，例如域名无法解析或返回 404，不等于部署失败。如果这是首次发布，且上一步的部署没有成功或没有
     创建，结果是 `failure`；否则先恢复访问，再重新读取。

5. 写入结果，`<ID>` 是该记录的 `id`：

   ```bash
   gh api --method POST repos/illusion-tech/laneflow/deployments/<ID>/statuses \
     -f state=<success 或 failure> -F auto_inactive=false
   ```

之后重新发起请求。不要删除记录：编号与当前版本都从它们得出。

[website]: ../design/website.md
[site-readme]: ../../site/README.md
[records]: https://github.com/illusion-tech/laneflow/deployments/site-release
[workflow]: https://github.com/illusion-tech/laneflow/actions/workflows/site-release.yml
