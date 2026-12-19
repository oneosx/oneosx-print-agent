# 发布

[English](release.md) | [简体中文](release.zh-CN.md)

混沌打印助手的发布物只由 GitHub Actions 构建（`.github/workflows/release.yml`），不接受本地构建的文件。本文说明怎么出一个版本、怎么核对下载的文件，以及怎么配置 macOS 和 Windows 的代码签名。

## 发布物

| 文件 | 构建机 | 说明 |
| --- | --- | --- |
| `oneosx-print-agent-<版本>-windows-x64.exe` | `windows-latest` | Windows 10 / 11 x64，单个 exe，静态链接 C 运行库 |
| `oneosx-print-agent-<版本>-windows-arm64.exe` | `windows-11-arm` | Windows 11 ARM64，单个 exe |
| `oneosx-print-agent-<版本>-macos-universal.dmg` | `macos-latest` | 通用版磁盘映像（Apple 芯片和 Intel），macOS 11 及以上；打开后把 `.app` 拖进“应用程序” |
| `oneosx-print-agent-<版本>-linux-x64.AppImage` | `ubuntu-22.04` | 单文件，内含 WebKitGTK；需要 glibc 2.35 及以上 |
| `oneosx-print-agent-<版本>-linux-arm64.AppImage` | `ubuntu-22.04-arm` | 同上，ARM64 |
| `oneosx-print-server-<版本>-linux-x64.tar.gz` | `ubuntu-22.04` | 无界面服务器：程序、systemd 服务文件、安装说明（[server.md](server.zh-CN.md)）、许可证 |
| `oneosx-print-server-<版本>-linux-arm64.tar.gz` | `ubuntu-22.04-arm` | 同上，ARM64（树莓派 4 / 5 等 64 位系统） |
| `SHA256SUMS` | | 以上所有文件的 SHA-256 |

每个文件都有 GitHub 的构建来源证明（SLSA build provenance），证明它由本仓库某次提交的这个工作流构建。

Linux 构建机固定为 Ubuntu 22.04，是为了让程序能在较老的发行版上运行（glibc 2.35：Ubuntu 22.04、Debian 12、Raspberry Pi OS Bookworm、Fedora 36 及以后）。不要改成 `ubuntu-latest`。

## 出一个版本

1. 改根目录 `Cargo.toml` 里的 `workspace.package.version`（[语义化版本](https://semver.org/lang/zh-CN/)），合并到 `main`。
2. 先试跑：GitHub 仓库页面 → **Actions** → **Release** → **Run workflow**，分支选 `main`。试跑构建全部文件、签名、算校验和、生成构建来源证明，但不发布。跑完在这次运行的页面底部 **Artifacts** 里下载文件，按下文“核对下载的文件”检查。
3. 打标签并推送，标签必须是 `v` 加上第 1 步的版本号：

   ```bash
   git tag v0.2.0
   git push origin v0.2.0
   ```

4. 工作流跑完后，仓库的 **Releases** 页面出现这个版本，附带全部文件和 `SHA256SUMS`。

标签和版本号对不上时工作流第一步就失败，不会构建。

### 正式版和预发布版

满足下面全部条件才发正式版，否则发预发布版（Pre-release），发布说明里写明哪部分未签名：

- Windows 两个 exe 已签名（配置了下文的 Windows 签名）；
- macOS 的 `.app` 和 `.dmg` 已签名并经过 Apple 公证（配置了下文的 macOS 签名）；
- 版本号不带 `-`（`0.2.0-beta.1` 这类始终是预发布版）。

Linux 没有统一的平台签名机制，AppImage 和服务器程序靠校验和与构建来源证明核对。

### 工作流的各个任务

| 任务 | 做什么 |
| --- | --- |
| Version | 读版本号；由标签触发时检查标签和版本号一致 |
| Windows x64 / arm64 | 各自在对应架构的机器上构建 exe |
| Sign Windows | 配了 Windows 签名就给两个 exe 签名并检查签名，没配就原样传下去 |
| macOS universal | 构建通用版 `.app` 和拖装 DMG；配了 macOS 签名就签名、公证并装订 `.app` 和 `.dmg`，没配就临时签名（ad-hoc）；检查两种架构、签名、DMG 里的“应用程序”链接和内容 |
| Linux x64 / arm64 | 构建 AppImage 和服务器程序，打包服务器 tar.gz |
| Checksums, provenance, release | 生成 `SHA256SUMS`、构建来源证明；由标签触发时创建 GitHub Release |

签名只配了一部分（比如漏了一个 secret）时，对应任务直接失败并列出缺了哪些，不会悄悄出一个没签名的版本。

## 核对下载的文件

校验和（文件和 `SHA256SUMS` 放在同一个目录）：

```bash
sha256sum -c SHA256SUMS --ignore-missing          # Linux
shasum -a 256 -c SHA256SUMS --ignore-missing      # macOS
```

```powershell
Get-FileHash -Algorithm SHA256 .\oneosx-print-agent-0.2.0-windows-x64.exe   # Windows，和 SHA256SUMS 里的值对比
```

构建来源证明（需要 [GitHub CLI](https://cli.github.com/)）：

```bash
gh attestation verify oneosx-print-agent-0.2.0-linux-x64.AppImage --repo oneosx/oneosx-print-agent
```

签名：

```bash
# macOS
codesign --verify --verbose=2 oneosx-print-agent-0.2.0-macos-universal.dmg
spctl --assess --type open --context context:primary-signature --verbose=4 oneosx-print-agent-0.2.0-macos-universal.dmg
xcrun stapler validate oneosx-print-agent-0.2.0-macos-universal.dmg

# 打开 DMG，拖出或打开其中的 .app 后
codesign --verify --deep --strict --verbose=2 "oneosx Print Agent.app"
spctl --assess --type execute --verbose=4 "oneosx Print Agent.app"   # 已公证时显示 source=Notarized Developer ID
```

```powershell
# Windows
Get-AuthenticodeSignature .\oneosx-print-agent-0.2.0-windows-x64.exe   # Status 为 Valid
```

## 签名配置

签名用的证书和密码都放在 GitHub 的 **环境（Environment）** `release` 里，只有发布工作流里需要它们的任务能读到。

### 第一步：建 `release` 环境

1. 仓库页面 → **Settings** → **Environments** → **New environment**，名字填 `release`，点 **Configure environment**。
2. **Deployment branches and tags** 选 **Selected branches and tags**，点 **Add deployment branch or tag rule** 加两条：
   - Ref type 选 **Tag**，填 `v*`（正式发布）；
   - Ref type 选 **Branch**，填 `main`（从 `main` 试跑时也能签名）。
3. 可选：勾 **Required reviewers** 并填自己，以后每次用到签名都要先在 Actions 页面点批准。

下面说的 secret（机密）和 variable（变量）都加在这个环境页面的 **Environment secrets** / **Environment variables** 里，不要加到仓库级别。也可以用 GitHub CLI：

```bash
gh secret set 名字 --env release --repo oneosx/oneosx-print-agent      # 回车后粘贴值
gh variable set 名字 --env release --repo oneosx/oneosx-print-agent --body "值"
```

### macOS：Developer ID 签名和公证

没有签名和公证的 `.dmg` 和里面的 `.app` 从网上下载后，macOS 会拦着不让打开，用户要到“系统设置”里手动放行。配好下面 6 个 secret 后，工作流会用 Developer ID 证书签名、提交 Apple 公证并把公证票据装订进 `.app` 和 `.dmg`，用户打开 DMG、拖进“应用程序”即可打开。

需要：一台 Mac、一个开启了双重认证的 Apple 账户。

1. **加入 Apple Developer Program。** 在 [developer.apple.com/programs/enroll](https://developer.apple.com/programs/enroll/) 用 Apple 账户报名，年费 99 美元（中国大陆 688 元）。以公司名义报名需要公司的邓白氏编码（D-U-N-S Number），没有的话报名页面会引导免费申请，通常要几个工作日；以个人名义报名则证书上显示个人姓名。审核通过后才能继续。
2. **在 Mac 上生成证书请求。** 打开“钥匙串访问” → 菜单栏“钥匙串访问” → “证书助理” → “从证书颁发机构请求证书…”。填自己的邮箱和名字，选“存储到磁盘”，得到一个 `.certSigningRequest` 文件。
3. **申请 Developer ID 证书。** 打开 [Certificates, Identifiers & Profiles](https://developer.apple.com/account/resources/certificates/list)，点 **+**，选 **Developer ID Application**（不是 Developer ID Installer，也不是 Apple Distribution），Profile Type 选 **G2 Sub-CA**，上传第 2 步的文件，下载得到的 `.cer` 文件并双击，它会装进“钥匙串访问”的“登录”钥匙串。只有团队的账户持有人（Account Holder）能申请这种证书。
4. **导出 .p12。** 在“钥匙串访问”左侧选“登录”，上方选“我的证书”，找到 `Developer ID Application: 你的名字 (XXXXXXXXXX)`，展开能看到下面挂着私钥。右键这一行 → “导出…”，格式选“个人信息交换 (.p12)”，设一个密码。
5. **把 .p12 转成文本。** 在“终端”里运行（文件名换成你的）：

   ```bash
   base64 -i ~/Desktop/DeveloperID.p12 | pbcopy
   ```

   剪贴板里的内容就是 `APPLE_CERTIFICATE`。第 4 步设的密码是 `APPLE_CERTIFICATE_PASSWORD`。
6. **查签名身份。** 在“终端”里运行 `security find-identity -v -p codesigning`，复制引号里的整串，例如 `Developer ID Application: Example Co., Ltd. (AB12CD34EF)`，这是 `APPLE_SIGNING_IDENTITY`。括号里的 10 位字符是 `APPLE_TEAM_ID`（也可以在 [developer.apple.com/account](https://developer.apple.com/account) 的 Membership details 里看到 Team ID）。
7. **生成 App 专用密码。** 登录 [account.apple.com](https://account.apple.com/) → “登录与安全” → “App 专用密码” → 新建，名字填 `oneosx notarization`。得到的 `xxxx-xxxx-xxxx-xxxx` 是 `APPLE_PASSWORD`；Apple 账户的邮箱是 `APPLE_ID`。不要用 Apple 账户本身的密码。
8. **填进 `release` 环境的 Environment secrets：**

   | 名字 | 值 |
   | --- | --- |
   | `APPLE_CERTIFICATE` | 第 5 步的 base64 文本 |
   | `APPLE_CERTIFICATE_PASSWORD` | 第 4 步设的 .p12 密码 |
   | `APPLE_SIGNING_IDENTITY` | 第 6 步的整串 |
   | `APPLE_TEAM_ID` | 第 6 步的 10 位 Team ID |
   | `APPLE_ID` | Apple 账户邮箱 |
   | `APPLE_PASSWORD` | 第 7 步的 App 专用密码 |

9. **试跑。** 按“出一个版本”第 2 步手动跑一次，macOS 任务的日志里应出现 `Notarizing` 和 `stapling`（`.app` 和 `.dmg` 都会公证并装订票据），“Verify and package”这一步通过。
10. **收尾。** 删掉桌面上的 `.p12` 和终端里的剪贴板内容。证书和私钥仍在你 Mac 的钥匙串里，可以再导出。

注意：

- Developer ID 证书有效期 5 年，到期前按第 2–8 步换新证书。已签名并带时间戳的旧版本不受证书到期影响。
- 公证一般几分钟，偶尔要更久；Apple 拒绝时日志里有提交编号，可以在 Mac 上用 `xcrun notarytool log <编号> --apple-id … --team-id … --password …` 查看原因。
- `.p12` 或 App 专用密码泄露时：在 Certificates 页面吊销证书（Revoke），在 account.apple.com 删除那个 App 专用密码，再按上面的步骤重新生成。

### Windows：代码签名

没有签名的 exe 下载后，Windows SmartScreen 会提示“Windows 已保护你的电脑”，文件属性里也看不到发布者。签名后显示经过验证的发布者名称。签名不等于马上没有 SmartScreen 提示：新证书需要一段时间、一定数量的下载积累信誉，之后每个版本都用同一个发布者签名，信誉会延续。EV 证书现在也不再跳过这一步，不必为此多花钱。

可选的签名方式：

| 方式 | 费用（参考） | 谁能用 | 工作流 |
| --- | --- | --- | --- |
| A. Azure Artifact Signing（原名 Trusted Signing） | 每月 9.99 美元 | 美国、加拿大、欧盟、英国、澳大利亚、新西兰、日本、韩国、新加坡、瑞士、挪威、以色列的公司；个人只限美国、加拿大 | 已内置，配好即用 |
| B. 证书机构的 OV 代码签名证书 + 云签名服务 | 每年数百美元起 | 任何地区的公司（含中国大陆） | 需要把签名那一步换成证书机构提供的步骤 |

可以用 Artifact Signing 的地区和主体以 [微软的说明](https://learn.microsoft.com/azure/artifact-signing/quickstart) 为准。中国大陆注册的公司目前不在名单里，用方式 B。

#### 方式 A：Azure Artifact Signing

需要：一个付费的 Azure 订阅（免费试用订阅不行）、能证明公司身份的材料。下面用 [Azure 门户](https://portal.azure.com/) 操作，也可以照微软文档用 `az` 命令行。

1. **注册服务。** 门户里打开“订阅” → 你的订阅 → “资源提供程序”，搜 `Microsoft.CodeSigning`，点“注册”，等状态变成 Registered。
2. **建签名账户。** 门户顶部搜索 **Artifact Signing**（老界面叫 Trusted Signing）→ 创建账户：选订阅、新建资源组、填账户名（3–24 位字母数字，全局唯一，不能以 `one` 开头，例如 `chaosprint`）、选区域、定价层选 **Basic**。创建后在账户的“概述”里记下 **账户 URI**，例如 `https://eus.codesigning.azure.net/`，它和区域对应。
3. **身份验证。** 在签名账户里打开 **Identity validations** → **New identity** → **Public** → 选 **Organization**，按表格填公司信息并上传材料（12 个月内签发的）。如果按钮是灰的，先在账户的“访问控制 (IAM)”里给自己分配 **Artifact Signing Identity Verifier** 角色。审核通常 1–30 个工作日，状态变成 **Completed** 后继续。
4. **建证书配置。** 在签名账户里打开 **Certificate profiles** → **Create** → **Public Trust**（不要选 Public Trust Test），名字例如 `oneosxrelease`，选第 3 步通过的身份验证，创建。
5. **给工作流建一个身份。** 门户搜 **Microsoft Entra ID** → “应用注册” → “新注册”，名字填 `oneosx-release-signing`，其余默认，注册。在“概述”里记下 **应用程序(客户端) ID** 和 **目录(租户) ID**。再打开“证书和密码” → “客户端密码” → “新客户端密码”，有效期选 24 个月，复制生成的 **值**（只显示这一次）。
6. **授权它签名。** 回到第 4 步的证书配置 → “访问控制 (IAM)” → 添加角色分配 → 角色选 **Artifact Signing Certificate Profile Signer**（老界面叫 Trusted Signing Certificate Profile Signer）→ 成员选第 5 步的 `oneosx-release-signing` → 保存。只给这一个角色、只在这个证书配置上。
7. **填进 `release` 环境。**

   Environment secrets：

   | 名字 | 值 |
   | --- | --- |
   | `AZURE_TENANT_ID` | 第 5 步的目录(租户) ID |
   | `AZURE_CLIENT_ID` | 第 5 步的应用程序(客户端) ID |
   | `AZURE_CLIENT_SECRET` | 第 5 步的客户端密码的值 |

   Environment variables：

   | 名字 | 值 |
   | --- | --- |
   | `AZURE_SIGNING_ENDPOINT` | 第 2 步的账户 URI |
   | `AZURE_SIGNING_ACCOUNT` | 第 2 步的账户名 |
   | `AZURE_CERTIFICATE_PROFILE` | 第 4 步的证书配置名 |

8. **试跑。** 手动跑一次 Release，“Sign Windows”任务的“Verify signatures”一步会列出每个 exe 的签名者。

注意：

- 客户端密码到期前（第 5 步选的 24 个月）新建一个、更新 `AZURE_CLIENT_SECRET`、试跑通过后删掉旧的。泄露时立即在“证书和密码”里删除它。
- Artifact Signing 的证书每天自动更新、只有 72 小时有效期，靠时间戳保证旧签名长期有效，工作流已经带上时间戳。
- 按月计费，不足一个月也按整月算。

#### 方式 B：OV 代码签名证书 + 云签名

从 2023 年 6 月起，所有公开信任的代码签名证书的私钥都必须放在硬件里（USB 密钥或证书机构的云端 HSM），不再发 `.pfx` 文件，所以不能把证书文件存进 GitHub。在 CI 里签名要选证书机构的 **云签名** 服务，例如 DigiCert KeyLocker、SSL.com eSigner、GlobalSign、Certum SimplySign。

1. 向证书机构（或其国内代理商）购买 **OV 代码签名证书（Code Signing，组织验证）**，购买时选“云签名 / cloud HSM”交付方式。准备营业执照、对公电话等材料，按机构要求完成组织验证，通常几个工作日。
2. 按机构文档开通云签名，拿到它的 API 凭据（不同机构叫法不同，例如用户名、密码、TOTP 密钥或 API Key），存进 `release` 环境的 secrets。
3. 修改 `.github/workflows/release.yml` 的 `sign-windows` 任务：把“Check the signing configuration”里检查的变量和“Sign with Azure Artifact Signing”一步，换成该机构给的 GitHub Actions 步骤或命令行工具（对 `dist\*.exe` 签名，摘要算法 SHA-256，带 RFC 3161 时间戳）。“Verify signatures”和后面的步骤保持不变。

这一步改的是工作流本身，提交前先在分支上用 **Run workflow** 试跑。

## 本地构建

本地构建只用于开发和自测，不能当发布物分发。

```bash
pnpm install
pnpm tauri build --no-bundle                                   # Windows：target/release/oneosx-print-agent.exe

rustup target add aarch64-apple-darwin x86_64-apple-darwin            # macOS 通用版，只需一次
pnpm tauri build --target universal-apple-darwin --bundles app,dmg     # target/universal-apple-darwin/release/bundle/{macos,dmg}/

pnpm tauri build --bundles appimage                            # Linux：target/release/bundle/appimage/
cargo build --release --bin oneosx-print-server                # 服务器：先有 ui/dist（上一条命令会构建它）
```

macOS 本地构建默认临时签名（`tauri.conf.json` 里 `signingIdentity` 为 `-`）。在本机设置上面 macOS 那 6 个环境变量再构建，就会用 Developer ID 签名并公证；工作流还会单独公证并装订最外层的 DMG。
