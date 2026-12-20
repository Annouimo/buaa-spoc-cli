# buaa-spoc-cli

按需获取用户有权访问的北航 SPOC 课堂原材料。当前只有最小登录入口和会话状态检查，复用 [UBAA v2.3.0](https://github.com/BUAASubnet/UBAA/tree/v2.3.0) 的 `ubaa-core` 交互认证流程。

## 当前命令

```sh
buaa-spoc login [--username 学号] [--config-dir 目录]
buaa-spoc status [--config-dir 目录]
```

- `login` 在终端隐藏输入密码，调用 Core 的静默登录流程（Core 自动识别图片验证码），成功后由 Core 把会话 Cookie 持久化到 `<config-dir>/session.json`。密码只在内存中使用，不落盘。
- `status` 打开已有会话调用 `auth_status` 检查有效性；没有会话时返回退出码 3。
- 默认资料目录为 `$XDG_CONFIG_HOME/buaa-spoc`，未设置时用 `~/.config/buaa-spoc`。使用 `--config-dir` 可与官方 UBAA 的数据目录保持独立。
- `session.json` 含登录 Cookie，属于敏感材料，不要提交或分享。项目内的 `.ubaa_local/` 已忽略。

## 构建

需要 Rust 1.100 或更新版本：

```sh
cargo build
```
