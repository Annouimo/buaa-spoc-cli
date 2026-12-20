# 项目开发约定

遵循[通用方法](https://github.com/Annouimo-Atlas/methodology/blob/main/AGENTS.md)与[软件开发约定](https://github.com/Annouimo-Atlas/methodology/blob/main/软件开发/AGENTS.md)。这里是本项目特有要求。

## 范围与权威来源

- 只做“按需取得用户有权访问的北航 SPOC 课堂原材料”：登录、个人课程与按日可见课堂发现、单课次导出。不做整门课批量导出、全局资源搜索、板书提取、OCR、AI 加工、图形课程客户端、独立服务端、自动更新或包管理器分发。按日列表只覆盖账号可见课次，不承诺全校或整学期完整覆盖，不枚举 ID。
- 认证和课堂读取复用 `ubaa-core`，版本锁定在 `Cargo.toml` / `Cargo.lock` 的 git 提交。当前上游最小改动（MSA 课程 ID 目录入口、按日课堂列表、`hzresource.msa.buaa.edu.cn` 媒体与图片主机兼容）在 `Annouimo/UBAA` 的 `feat/spoc-classroom-day-discovery` 分支，实际依赖版本见 `Cargo.toml`。不要复制上游认证或协议解析逻辑；需要新能力先评估上游接口。
- 用户文档保持职责分离：`README.md` 面向普通学生（不写 CLI 教程），`SKILL.md` 面向使用工具的 Agent，开发约定在本文件。三者随压缩包一起发布，改动行为时同步更新。
- 临时交接文档完成后删除。新发现追加到 `records/`，按自然阶段提交。

## 安全与隐私

- Web 登录页只监听 `127.0.0.1` 随机端口；必须校验 Host、Origin 和随机令牌；提交后轮换令牌；成功、取消、超时或进程退出时关闭监听。页面资源内嵌，不加载外部脚本或字体。
- 凭据只能通过本机表单或终端隐藏输入进入内存，禁止写入 URL、日志、命令行参数、错误消息或返回给 Agent。不要读取、打印或提交 `session.json` / Cookie。
- 终端与 Web 两种登录方式共用同一认证函数和配置目录。`logout` 只清理所选配置目录的本地会话并说明范围。
- 导出文件不得包含临时签名地址。真实材料、会话、凭据、Cookie 只放本地被忽略的 `.ubaa_local/` 或用户指定目录，不能提交。
- 课堂媒体与 PPT 图片主机白名单只允许 `resource.msa.buaa.edu.cn` 与 `hzresource.msa.buaa.edu.cn` 的 HTTPS 地址且不允许端口或用户信息；重定向也只允许白名单主机，拒绝未知来源。PPT 下载客户端不得携带登录 Cookie 或 Authorization；不要把凭据隔离放宽。

## 实现与验证

- 构建：`cargo build --locked`；测试：`cargo test`。需要 Rust 1.100+；不要引入 `unsafe`。
- 修改登录、会话、Web 服务、课堂发现、标识解析、导出状态分类或打包流程时补相应测试。Web 测试至少覆盖非法 Host/Origin/令牌拒绝、成功登录、失败重试与令牌轮换、取消、超时和 HTML 转义；课堂发现至少覆盖标识区分与不伪造 kcid、分页与空结果、异常条目拒绝和媒体主机白名单兼容/拒绝回归。
- 导出成功不等于全部材料可用，`manifest.json` 必须区分 `present` / `empty` / `failed` / `skipped`；图片下载失败不能丢掉时间轴和其它材料。清单保留真实 `msa_course_id`、`sub_id` 与 `course_identifier`，MSA 入口的 `kcid` 为空，不伪造。
- 发布前用 `scripts/package.py` 生成候选包，并在干净目录只从压缩包演练；GitHub Actions 只构建和上传 artifact，不创建标签或 Release。合并与正式发布需用户授权。
- 依赖保持宽松许可；新增依赖时核对许可证与运行库要求，并在记录中说明。
