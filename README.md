# buaa-spoc-cli

按需获取用户有权访问的北航 SPOC 课堂原材料。当前实现复用 [UBAA v2.3.0](https://github.com/BUAASubnet/UBAA/tree/v2.3.0) 的 `ubaa-core` 完成登录、会话恢复与课堂读取。

## 标识

- **SPOC 课程标识（kcid）**：`buaa-spoc courses` 返回的 `course_id`，形如 `2026-2027-1-B090011037-071551`。`catalog` / `session` / `export` 命令接收这种标识。
- **MSA 课堂课程标识**：`catalog` 内部映射得到的数字 `msa_course_id`，例如 `157674`。Core 的节次播放源与 PPT 接口需要它，CLI 已自动处理并写入导出清单。
- **节次标识（sub_id）**：某次课的标识，例如 `6081502`。
- **资源标识（resource_guid）**：教师播放源上的 GUID，逐字稿、摘要、PPT 时间轴按它查询；已写入导出清单。

## 命令

```sh
buaa-spoc login [--username 学号] [--config-dir 目录]
buaa-spoc status [--config-dir 目录]
buaa-spoc courses [--json] [--config-dir 目录]
buaa-spoc catalog <kcid> [--json] [--config-dir 目录]
buaa-spoc session <kcid> <sub_id> [--json] [--config-dir 目录]
buaa-spoc export <kcid> <sub_id> <out> [--images] [--config-dir 目录]
```

- `login` 在终端隐藏输入密码，调用 Core 的静默登录流程（Core 自动识别图片验证码），成功后把会话 Cookie 持久化到 `<config-dir>/session.json`。密码不落盘。
- `status` 用已保存会话调用 `auth_status` 检查有效性；无会话或全部失效返回退出码 3。
- `export` 将逐字稿、摘要、PPT 时间轴分别写出；`--images` 同时把 PPT 原图下载到 `<out>/slides/`，并调用 Core 的本地分析标记签到页、黑屏与连续重复页。
- 默认资料目录为 `$XDG_CONFIG_HOME/buaa-spoc`，未设置时用 `~/.config/buaa-spoc`。使用 `--config-dir` 与官方 UBAA 数据目录保持独立。
- `session.json` 含登录 Cookie，属于敏感材料，不要提交或分享。项目内 `.ubaa_local/` 已忽略。

## 导出目录

```text
<out>/
  manifest.json    课次、教师资源标识、各材料状态与来源
  transcript.json  逐字稿分段（begin_ms / end_ms / text）
  summary.json     摘要、关键词、问答、章节（有数据时）
  slides.json      PPT 时间轴（offset_ms、图片相对路径与本地分析标记）
  slides/0000.jpg  PPT 原图（使用 --images 时）
```

`manifest.json` 的每种材料状态：

- `present`：读取成功且有数据；
- `empty`：请求成功但学校未提供该类数据（no data）；
- `failed`：请求失败，附带稳定 `code`、`message`、`retryable`；
- `skipped`：没有教师资源标识，未尝试读取。

临时签名地址不写入导出文件。

## 构建

需要 Rust 1.100 或更新版本：

```sh
cargo build
cargo test
```
