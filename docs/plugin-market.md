# 发布静态插件市场

如果只在自己的电脑上调试插件，参见[通过本地插件市场安装](plugin-cli.md#通过本地插件市场安装)。本地开发模式直接读取签名包，无需生成或部署静态站点。

在发布机准备已签名的 `.agipkg` 和源列表。生成器只读取文件或发出 GET 请求，不上传制品，也不运行包内脚本、WASM 或 MCP 进程。将输出目录部署到静态站点即可。运行宿主只需要索引与包的读取权限。

## Cloud 通过可信代理访问市场

Cloud 默认采用严格策略。代理有时将域名解析为 `198.18.0.0/15` 内的合成地址。若无法确认代理来源，请保留严格策略，让域名返回正常公网地址。使用可信代理时，可以选择临时开发开关或保存管理员授权。

### 在本机临时启用

运行 `make dev DEV_MARKET_FAKE_DNS=1`。开发启动器也接受项目 `.env` 中的同名选项，命令行优先。只有绑定回环地址的 Cloud 能接受 `--dev-market-fake-dns`。该开关只对当前进程的官方插件市场生效，不会写进已保存的策略。用 `make dev DEV_MARKET_FAKE_DNS=0` 重启即可关闭。已经保存的管理员授权仍然有效。

| 域名 | 访问用途 |
| --- | --- |
| `s1366560.github.io` | 读取索引和签名 |
| `github.com` | 请求发布的插件包 |
| `release-assets.githubusercontent.com` | 从重新验证过的 GitHub 下载地址读取包 |

默认拒绝列表与管理员设置的主机规则仍然生效。例外不会开启系统代理、自动重定向或内网访问。宿主仍校验 TLS、签名和包摘要。

### 保存或撤销按用途的例外

1. 宿主管理员进入 **设置 → 网络安全**。从严格模式切换到自定义，保持全局合成 DNS、系统代理和自动重定向关闭。
2. 在 **按用途授权 Fake-IP** 中点 **添加官方市场域名**。其他源按实际需要填写精确域名，每行一个。每种用途最多 64 个域名，支持 ASCII 域名和 Punycode，不接受 IP、URL、通配符和端口。全局允许列表非空时也必须允许目标域名，禁止列表优先。
3. 在 **策略实时测试** 中选择插件市场，输入 `https://s1366560.github.io/agi-stack/index.json`。测试仅检查策略和 DNS，不下载插件。切到通用请求可以对照。仅当解析结果全部是合成地址时才需要这项例外。
4. 保存后重新检查更新。移除相应域名再保存即可撤销。Cloud 的恢复默认操作会回到严格模式，进程级开发开关需要另外关闭。已经建立的 MCP WebSocket 连接在重连时重新检查。

授权按用途隔离。插件市场和 Web Fetch 限 HTTPS 默认端口，MCP 还支持 WSS 默认端口。混合地址响应不享受例外。[模型 API 的授权](model-network.md)由模型设置单独管理。

### 区分下载失败和缺包

| 诊断 | 建议操作 |
| --- | --- |
| `MARKET_SYNTHETIC_DNS_DENIED` | 核对报错域名，检查代理解析和该用途的授权 |
| `MARKET_NETWORK_DENIED` | 检查主机允许列表、禁止列表和地址类型 |
| `MARKET_DNS_FAILED` | 检查宿主机器的 DNS 服务 |
| `MARKET_UNAVAILABLE` | 检查网络连通性、服务状态和返回的 HTTP 状态码 |

刷新失败时可能仍然看到缓存中的条目。索引不可用时，空结果无法证明已是最新版本。开发机可以在编译 Host 后运行下列公开市场验收。测试使用临时 Desktop 和 Cloud 配置，需要网络访问。

```sh
DEV_MARKET_FAKE_DNS=1 node --test --test-name-pattern='^public Cloud Edge and Cloud Sandbox releases$' tests/e2e/plugin_online_catalog.mjs
```

## 生成索引

将下方示例保存为 `sources.yaml`，替换示例域名、文件和仓库。相对路径从源列表所在目录解析。只保留 `kind: package` 即可断网构建。此时 `url` 是发布后客户端下载的地址，发布者需要保证该地址提供与 `path` 完全相同的字节。

```yaml
trusted_keys: ./trusted-keys.json
sources:
  - kind: package
    path: ./dist/demo-notes-1.0.0.agipkg
    url: https://releases.example.org/demo-notes-1.0.0.agipkg
  - kind: git
    url: https://api.github.com/repos/example/demo-tools/releases?per_page=100
  - kind: oci
    url: oci://ghcr.io/example/demo-views:1.2.0
```

```sh
agistack-host plugin index-gen --input ./sources.yaml --output ./site/index.json --title "AGI Stack Market"
```

`trusted_keys` 可省略，文件格式与 `plugin verify --trusted-keys` 一致。所有 `.agipkg` 都必须通过校验和与 Ed25519 验签。省略公钥表时可收录有效自签名包，指定公钥表时仅收录受信发布者的包。源没有可用版本、声明与包身份不一致、校验失败或同一插件的同一版本对应不同字节，都会中止生成。

### Git Releases

`git` 接受 GitHub、Gitea 或 GitLab 返回的单条 Release 或 Release 数组。上例的 GitHub `/releases?per_page=100` 地址会自动翻页，直到某页少于 100 条。若第 10 页仍满，生成器会报错，避免静默遗漏旧版本。其他地址按配置各读取一次，分页时请显式指定各页。

生成器跳过草稿，识别 `<plugin-id>@1.2.3` 或 `v1.2.3` 标签，从附件或 GitLab 的 `assets.links` 读取以 `.agipkg` 结尾的下载链接。每个 Git 来源同时最多下载 4 个包，按来源中的排列顺序逐包解压、验签并核对版本和标签声明的插件 ID。同一版本的相同制品保留首次出现的下载地址。后续副本也必须通过校验，内容冲突会中止生成。其他来源仍逐包读取。

### OCI

`oci://<registry>/<repository>:<version>` 使用明确的 SemVer 标签。Registry 以 Distribution v2 提供单层制品，层类型为 `application/vnd.agistack.plugin.v2+tar+gzip`。生成器和安装端会核对层大小、SHA-256 及包版本，每个包上限为 64 MiB。

如需私有仓库凭证，在需要拉取的机器上设置 `AGISTACK_OCI_AUTH_FILE` 指向只允许当前用户读取的 JSON 文件。键是含协议与非默认端口的 Registry 来源，例如 `https://registry.example.org`。值可用 `bearer` 字段，或 `username` 和 `password` 字段。Harbor 可使用只读机器人账号，ECR 可用用户名 `AWS` 与短期登录密码。凭证须由部署方刷新，不可写入索引、源列表或版本库。

Bearer 质询只允许同源的 `/token`、`/service/token` 或 `/v2/token`，令牌请求限定为目标仓库的 `pull` 权限。制品地址使用无查询参数、无用户信息和片段的稳定 HTTPS 地址或 OCI 引用。网络请求使用宿主的 DNS 校验与连接固定策略，拒绝回环和私网目标。镜像服务需要提供符合该策略的可达端点。仅对 GitHub Release 附件、GHCR 层和 ECR 层允许向对应的 GitHub CDN 或同区域 S3 发起一次独立的下载请求，且不会转发仓库凭证。

### 兼容旧索引和 npm

迁移期可单独生成旧包索引。下面第一项指向 npm 的包元数据，第二项指向本仓 `dsh_v1` 解析器支持的 `version: 1`、`packages[]` 索引。同一个索引适配器可只读展示 DeepSeek Harness 的 `format: 1`、`plugins[]` 元数据。npm 或固定提交的 Git 源只能预览。解析器不会从名称生成下载地址，市场隐藏安装操作。

```sh
agistack-host plugin preview index.json --base-url https://example.org/catalog/index.json
agistack-host plugin preview package.json
```

`preview` 从本地 JSON 读取元数据，不执行脚本、拉取 Git 或运行补丁。`dsh.bundle.patch` 可为单个相对路径或数组。预览保留顺序，实际旧格式导入只支持可转换的单补丁。参考项目 `packages/bundle/` 的 7 份清单均可预览，其中 `web-app` 和 `sdk-preset` 分别列出 7、6 条补丁。

缓存键包含索引 ID、格式、URL 和公钥。同一代次的同源并发请求共享结果。换源、换钥或移除源后，旧请求不能覆盖当前结果。手动刷新跳过缓存。

```yaml
sources:
  - kind: npm
    url: https://registry.npmjs.org/example-dsh-plugin
  - kind: dsh_v1
    url: https://plugins.example.org/index.json
```

旧版 `.tgz` 或 `.tar.gz` 每包上限为 16 MiB。包内 `package/package.json` 应含 `dsh` 或 `agistack` 配置，仅允许声明式插件或 MCP。提供摘要时会检查 SHA-256 或 npm 的 SHA-256、SHA-512 SRI。无签名旧包的 `signer_key_id` 为 `null`，与要求受信发布者的 `trusted_keys` 配置不兼容。

## 部署和安装

- 将 `site/index.json`、`site/index.json.sig`（如启用签名）与同级 `icons/` 一起发布。宿主的市场配置使用 `dsh_v1` 索引及该 JSON 的 HTTPS 地址，并可配置可选 `public_key`（Base64 Ed25519 公钥）强制校验证书签名。
- 根对象包含 `version: 1`、`title`、`generated_at` 和 `packages`。每个插件默认需至少一个稳定版（传入 `--include-prerelease` 时允许仅含预发布版），摘要取最高稳定版，并自动包含 `updated_at`（以及 GitHub 仓库的 `stars`/`forks`）。各版本按 SemVer 降序写入 `versions`，每项提供 `version`、`prerelease`、`published_at`、`compatibility.host_api`、`download_url`、`sha256` 和 `signer_key_id`。使用插件 ID 安装默认稳定版，使用 `<id>@<version>` 指定版本。
- `locales` 按语言保存最高稳定版 `locale/*.json` 的 `meta` 对象。使用静态 SVG 图标，禁止脚本、事件属性和外部引用。最多 16 KiB 的 `icon.svg` 以 Base64 数据 URL 内联，较大的图标写入 `icons/<id>-<hash8>.svg`，最大 256 KiB。生成器先写图标再替换索引，清理上一版中已过期且内容匹配的图标。最终索引上限为 8 MiB。
- 下载时使用索引的归档摘要校验字节，安装预览中的 `package_sha256` 绑定解包后的实际文件和发布者信任状态。提交安装时将该值原样传入 `expected_sha256`。宿主独立检查签名和发布者信任，市场提供的密钥 ID 不授予安装权限。

## 预览和安装组合包

1. 管理员通过 `GET /api/v1/plugins/market/packs` 查看组合包和安装数。使用 `POST /api/v1/plugins/market/plan` 提交 `{"specs":["pack:core-agent"]}`。支持多个组合包及独立插件 ID。
2. 宿主优先读取[本地签名包](plugin-cli.md#首次安装)，缺失时只读取启用且身份匹配的官方签名索引。预览展示实际版本、必需权限、提供者和依赖关系。存在 `unresolved` 时整批不入队。停用的依赖需要管理员单独处理。
3. 确认时向 `POST /api/v1/plugins/install/batch` 提交原始 `specs` 和预览返回的 `plan_sha256`。宿主重新检查计划和每个包的内容、信任状态，计划已变化时须重新预览。组合包不接受风险或兼容性豁免。已安装项不覆盖。按依赖顺序执行的任务逐包提交，运行期失败仅回滚该包。

## 使用 GitHub 基础设施托管插件市场

本仓库已内置完整的 GitHub 基础设施模板，可零自建服务器运行官方或社区插件市场：

1. **制品分发**：插件作者使用 `.github/workflows/plugin-release.yml` 或本地执行 `agistack-host plugin publish` 将签名后的 `.agipkg` 发布到 **GitHub Releases** 或 **GHCR (`oci://ghcr.io/<org>/<repo>`)**。
2. **注册表配置**：在 `market/sources.yaml` 中登记插件的 GitHub Releases 或 GHCR 源，并在 `market/trusted-publishers.json` 中登记受信任发布者的 Ed25519 公钥。
3. [市场工作流](../.github/workflows/plugin-market-index.yml)对 PR 和 `main` 推送分别按路径触发。命中路径的 PR 只做验证。正式发布可由命中路径的 `main` 推送、每小时刷新、`repository_dispatch (plugin-released)` 或手动运行触发。手动在 `main` 上验证时请选 `read_only=true`，默认会发布。并发和构建复用规则见 [CI 维护指南](ci-performance.md)。
   - 自动向 `https://api.github.com` 请求注入 `GITHUB_TOKEN`（严格限制主机为 `api.github.com`，不会向任何第三方域名转发凭证）以规避匿名 API 限流，并自动抓取仓库 `stars` / `forks` / `repository` / `homepage`；
   - 正式发布前同时检查 `PLUGIN_SIGNING_KEY_B64` 和 `MARKET_SIGNING_KEY_B64`。PR 和手动 `read_only` 模式不发布。正式发布使用 `index-gen --sign-key` 生成 `site/index.json` 与旁路签名 `site/index.json.sig`。部署前执行 `index-verify`，再核对各第一方插件清单的版本和索引中的制品信息。
   - 将 `site/` 自动部署至 **GitHub Pages**。
4. **宿主端接入与镜像加速**：
   - 在宿主 Web UI（插件 -> `Indexes, Logs & Diagnostics`）或 `PUT /api/v1/plugins/market/indexes` 中添加 `dsh_v1` 索引 URL（例如 `https://<org>.github.io/<repo>/index.json`）并填入对应 Ed25519 公钥 `public_key`。
   - 如需在境内或企业内网加速，可在 GitHub Pages 前端挂载 Cloudflare 或对象存储静态镜像。宿主使用索引的 `public_key` 校验 `index.json.sig`，再按独立的发布者信任配置验证 `.agipkg`。有效签名不能证明索引是最新版本。更新已安装包时，宿主另行检查版本降级策略。


## 发布后在线验收

确认 Pages 发布完成后，在 `main` 手动运行工作流 [Verify live plugin provisioning](../.github/workflows/plugin-online.yml)。也可在已安装工作区依赖、已编译当前宿主的环境运行 `node --test tests/e2e/plugin_online.mjs`。测试先验签公开索引并核对仓库版本，然后分别使用空白 Desktop 和 Cloud 数据目录。它不传入种子包或自定义信任文件，会检查安装来源、发布者、版本和激活状态，最后通过安装的 Agent 完成本地 echo 回合。需要可用的公网 DNS 和 HTTPS 连接。
