---
name: buaa-spoc-cli
description: 帮助北航学生用本机预编译的 buaa-spoc 工具登录 SPOC、按日期或个人课程发现课堂、按需导出一节课的逐字稿、摘要和 PPT，并按时间把转写与幻灯片对应起来。
---

# 北航 SPOC 课堂资料工具

按需取得用户有权访问的北航 SPOC 课堂原材料。只导出学校已有内容，不做 OCR、板书提取、转写、总结或批量导出。命令行参数以程序 `--help` 为准；本文说明操作流程和判断规则。

## 安全和隐私底线

- **绝不向用户索要密码或 Cookie**，不要让用户在对话中粘贴、发截图或写入文件；不要读取、打印、提交 `session.json` 或任何 Cookie。
- 登录必须由用户亲自在本机浏览器页面或终端中完成。Agent 只运行登录命令并等待结果。
- 不要把真实材料、会话、Cookie、临时签名地址提交到 Git 或公开分享；导出目录由用户决定保留位置。
- `login` 启动的页面只绑定 `127.0.0.1` 随机端口，带一次性随机令牌并校验 Host 与 Origin；不要绕过页面、修改代理或把登录页暴露到局域网。

## 交付选择与安装

两种输入：

1. **用户给仓库链接**：优先从该仓库的正式发布附件获取预编译包；尚未发布正式版本时，使用仓库 GitHub Actions 构建产物，并如实说明候选包与正式下载步骤的验证状态。选择与当前系统匹配的包：
   - Linux x86_64 → `buaa-spoc-linux-x86_64.tar.gz`
   - macOS arm64 → `buaa-spoc-macos-arm64.tar.gz`
   - Windows x86_64 → `buaa-spoc-windows-x86_64.zip`
2. **用户直接给压缩包**：不需要访问仓库，直接解压即可。

检查当前系统与架构（如 `uname -s -m`、Windows 的 `$env:PROCESSOR_ARCHITECTURE`），不要给不支持的平台（例如 Linux arm64、macOS Intel）安装错包。解压后确认包含可执行文件、`README.md`、`SKILL.md`、`LICENSE`。

- 若随包提供 `SHA256SUMS` / `.sha256`，先校验：Linux 用 `sha256sum -c`，macOS 用 `shasum -a 256 -c`，Windows 用 `Get-FileHash -Algorithm SHA256` 或 `certutil -hashfile`。
- 解压到用户可写的稳定目录并保留可执行权限；不要要求管理员权限或安装 Rust。
- 运行 `buaa-spoc --version` 和 `buaa-spoc --help` 确认可启动。Linux 上可用 `ldd buaa-spoc` 核对系统运行库；如缺少运行库，报告实际缺失项。

## 已有会话检查

先检查是否已有可用会话，避免重复登录：

```sh
buaa-spoc status --json
```

- 退出码 `0` 且 `authenticated: true`：复用现有会话。
- 退出码 `3` 或 `authenticated: false`：需要登录（或上次会话已失效）。按 JSON 中的 route 状态说明哪条路线不可用。
- 若用户指定了独立配置目录，所有命令都加 `--config-dir <目录>`；默认目录是 `$XDG_CONFIG_HOME/buaa-spoc` 或 `~/.config/buaa-spoc`。

## 引导用户登录

默认方式临时启动本机登录页并尝试打开系统浏览器：

```sh
buaa-spoc login
```

- 告诉用户：“请在本机打开的浏览器页面中亲自填写学号和密码，完成后告诉我。”等待命令结束，不要读取或要求用户转述页面内容。
- 浏览器自动打开失败时，程序会把带一次性令牌的本机链接打印到 stderr；可以让用户在同一台机器手动打开这个链接。
- 如果用户无法使用浏览器，或页面无法打开，使用终端回退：

```sh
buaa-spoc login --terminal
```

终端模式保留隐藏输入，密码不会回显。Agent 不应捕获、记录或在对话中复述密码；条件允许时应让用户在自己的终端里执行该命令。

- 登录失败（如密码错误、网络失败）会显示可理解的错误，可重试；每次提交后令牌会轮换，不要缓存旧页面或旧令牌。
- 取消、超过约 5 分钟超时、关闭进程都会关闭临时服务且不保存新会话；需要时重新运行 `login`。
- 登录成功后浏览器页面会提示返回 Agent，终端输出“登录成功”。之后再运行 `buaa-spoc status --json` 核对会话有效。

退出登录（只清除所选配置目录的本地会话与业务缓存，不影响其他配置目录或官方 UBAA）：

```sh
buaa-spoc logout
```

## 发现课程与节次

课程标识有几层，不要混用或伪造：

- `kcid`：`buaa-spoc courses --json` 返回的 `course_id`，形如 `2026-2027-1-B090011037-071551`，是个人 SPOC 课程标识。
- `msa_course_id`：数字课堂课程标识，来自 `discover` 的每日课堂列表，或由 `catalog` 从 `kcid` 映射得到。不要把 `msa_course_id` 当作 `kcid`，也不要为它编造 `kcid`。
- `sub_id`：某一节课的标识，例如 `6081502`。
- `resource_guid`：教师播放源的资源标识，用于取逐字稿、摘要和 PPT。

有两种互补的发现入口，覆盖范围不同，不要互相替代：

1. **个人 SPOC 课程**（`courses` 返回当前账号选课列表）：

```sh
buaa-spoc courses --json
buaa-spoc catalog <kcid> --json
buaa-spoc session <kcid> <sub_id> --json
```

2. **按日期发现可见课堂**（课堂平台每日课程列表，返回当天可见课次，不承诺全校或整学期完整覆盖）：

```sh
buaa-spoc discover --date 2026-12-15 --json
buaa-spoc discover --date 2026-12-15 --course "线性代数" --teacher "王永革" --page 1 --per-page 20 --json
buaa-spoc catalog --msa-course-id <msa_course_id> --json
buaa-spoc session --msa-course-id <msa_course_id> <sub_id> --json
```

- `--date` 使用 `YYYY-MM-DD`，省略时为东八区今天；支持往期日期。`--page` 从 1 开始，`--per-page` 为 1–100。根据输出中的 `total` 与 `has_more` 判断是否翻页，不要无限翻页或枚举课程 ID。
- `--course` 是课程名关键词，`--teacher` 是教师姓名；空结果表示该日期/筛选条件下没有匹配课次，不是学校没有该课程，可换日期或筛选条件，不要据此推断全校范围。
- 每日列表只把带真实 `msa_course_id` 与 `sub_id` 的条目当作课次，不使用返回课程/资源条目的全局搜索接口。结果直接带 `msa_course_id`、`sub_id`、课程名、教师、教室与时间，可继续调用 `catalog --msa-course-id`、`session --msa-course-id` 或 `export --msa-course-id`。
- 每日列表的 `sub_status` 是原始状态码；导出前优先用 `catalog --msa-course-id` 核对 `replay`（回放）状态、周次与时间，不要仅凭列表状态猜测可导出。

目录与节次选择：

- 课程目录由用户或 Agent 根据课程名、教师与时间选择；同名或信息不足时向用户确认。区分课程标识与具体课次 `sub_id`。
- `catalog` 列出节次、周次、开始时间、教室、状态。优先选择 `replay`（回放）且时间与用户描述相符的节次；`upcoming`、`no_replay` 不能导出回放；`other` 状态要如实说明。
- 如果 `catalog` 返回“该课程暂未在智学北航开通课堂”等业务错误，说明该课程没有课堂数据，不要反复重试。
- 使用 `kcid` 路径时，`catalog` 自动映射 MSA 课程 ID；使用 `--msa-course-id` 时清单中的 `kcid` 为空，`course_identifier` 标明实际入口，不要补造 `kcid`。
- `session` 用于确认播放源和教师 `resource_guid`；不要把播放源里的临时地址展示给用户。

## 按需导出

```sh
buaa-spoc export <kcid> <sub_id> <out> --images
buaa-spoc export --msa-course-id <msa_course_id> <sub_id> <out> --images
```

- 导出前先检查清单和输出目录：`out` 必须不存在或为空；已有导出结果不要覆盖、不要删除，改让用户指定新目录；不要把真实材料写进代码仓库或提交到 Git。
- 默认导出逐字稿、摘要、PPT 时间轴；用户需要看幻灯片时加 `--images` 下载 PPT 图片。导出后检查 `slides.json` 与 `slides/` 中实际文件是否齐全。
- **不能只看退出码**。命令成功可能只是部分材料存在，必须读取 `<out>/manifest.json` 检查 `materials` 中每一项：
  - `present`：有数据且已写出对应文件；
  - `empty`：请求成功但学校没有该类数据（例如没有摘要、没有 PPT），不是失败，不要因此重试；
  - `failed`：请求失败，`error` 中有 `code`、`message`、`retryable`；网络类错误可提示稍后重试，认证类错误引导重新登录；
  - `skipped`：该节没有教师资源标识，未尝试读取。
- 网站未提供材料（如无摘要、无 PPT）记为 `empty`，请求失败记为 `failed`；两者分开处理，不要把缺项当成失败反复重试，也不要把失败当成学校没有材料。
- `--images` 下载图片整体或部分失败时，`slides.json` 时间轴与其它材料仍会保留，`manifest.json` 的 slides 项会有 `download_failed` / `download_error`；向用户说明哪些图片缺失。
- 不要自动扩大为整门课批量导出；只处理用户明确要的课次。

## 按时间关联转写与 PPT

导出目录：

```text
<out>/manifest.json     课次、标识、来源和各材料状态
<out>/transcript.json   逐字稿分段：begin_ms / end_ms / text
<out>/summary.json      学校提供的摘要、关键词、问答、章节（如有）
<out>/slides.json       PPT 时间轴：offset_ms、图片相对路径与本地分析标记
<out>/slides/0000.jpg   下载的 PPT 原图（使用 --images 时）
```

关联方法（用普通脚本读取 JSON 即可，无需访问学校服务）：

1. 在 `transcript.json.segments` 中按用户描述找到目标句子，记录 `begin_ms`、`end_ms` 和原文。
2. 在 `slides.json.slides` 中按 `offset_ms` 升序，取 `offset_ms <= begin_ms` 的最后一个幻灯片作为该时刻画面；若没有则不早于它的最早一页。原始时间轴按毫秒保留，不要擅自加减 `time_offset_secs`。
3. 用该幻灯片的 `image` 相对路径打开图片，向用户同时给出原文、起止时间、幻灯片时间/序号/路径，以及可回查的课程标识（`kcid` 或 `msa_course_id`，以清单 `course_identifier` 为准）、`sub_id`、`resource_guid`。
4. 若幻灯片图片未下载（`download: failed` 或 `download_error`），仍可依据时间轴说明对应页，但不要声称已看过图片。

## 报告结果

汇报时区分：读取到的材料、缺失或失败的材料、验证依据。不要复述凭据、Cookie 或临时 URL；不要声称完成未验证的步骤。
