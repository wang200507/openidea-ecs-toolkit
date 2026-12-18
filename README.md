# ECS Toolkit for OpenIDEA

阿里云 ECS 部署与运维工具包。对标 JetBrains 生态的 Cloud Toolkit / Alibaba Cloud Toolkit，把「传包 → 重启 → 看日志」的日常循环搬进 OpenIDEA。

- 插件 ID：`wang200507.ecs-toolkit`
- 版本：0.1.1（SDK `openidea-plugin v0.1.58` / plugin API 1.21，随 OpenIDEA 0.1.58 发布）
- License：MIT

## 功能

1. **ECS 工具窗口**：右侧栏主机树，节点即操作入口 —— SSH 终端 / 各日志路径 / 部署 / 部署历史（最近一次结果与时间）；顶部「添加主机 / 编辑配置 / 刷新」。
2. **Add Host**：表单式添加主机（显示名 → 地址 → 端口 → 用户 → 私钥），无需手改 JSON；「编辑配置」在编辑器中打开 `.ecstoolkit.json`。
3. **Open SSH Terminal**：IDE 内交互式 ssh 终端，支持密码、私钥与 ssh-agent。
4. **Tail Remote Logs**：`tail -n N -F` 持续日志（终端页输出，`-F` 兼容日志轮转）。
5. **Deploy Artifact**：一键 `preCommand → scp 上传 → postCommand`（如停服务 → 传包 → 重启），输出进 Output 通道，成功后通知；**编辑器右键也有部署入口**（对标 Cloud Toolkit 的 Deploy to Host）。
6. **部署历史**：每主机保留最近 3 次（时间 / 成败 / 原因），树中直接查看。
7. **Exec Remote Command**：一次性远程命令（`df -h`、`systemctl status` 等）。
8. **Preferences / User Guide / About**：设置页直达、文档链接、版本信息。
9. **MCP 工具**：`ecs_list_hosts` / `ecs_exec` / `ecs_logs` 挂到 IDE 内置 MCP Server，AI Agent 可直接查主机、跑命令、取日志。

所有远程能力都通过系统自带 OpenSSH（`ssh` / `scp`）完成，插件不内置网络驱动、不保存任何凭据。

## 快速开始

1. 命令面板运行 **ECS Toolkit: Init Config File**，项目根生成 `.ecstoolkit.json`：
   ```json
   {
     "hosts": [
       {
         "name": "wangzhy.top",
         "host": "121.xx.xx.xx",
         "port": 22,
         "user": "root",
         "identityFile": "C:/Users/admin/.ssh/id_ed25519",
         "deploy": {
           "artifact": "dist/app.jar",
           "remotePath": "/opt/app/app.jar",
           "preCommand": "",
           "postCommand": "systemctl restart myapp"
         },
         "logPaths": ["/var/log/myapp/out.log"]
       }
     ]
   }
   ```
2. 编辑主机信息后运行 **ECS Toolkit: Refresh Hosts**（或点树顶部 Refresh）。
3. ECS 工具窗口点主机名即可开终端；点日志路径开始 tail；点部署节点（或右键 Deploy）一键发版。

## 配置字段

| 字段 | 必填 | 说明 |
|---|---|---|
| `name` / `host` | ✅ | 显示名与地址 |
| `port` / `user` | 默认 22 / `root` | |
| `identityFile` | 建议 | 私钥路径。**Deploy / Exec / MCP 是非交互调用，必须可用私钥认证**（配了 identityFile 或 ssh-agent 都行） |
| `deploy.artifact` / `remotePath` | 部署必填 | 产物建议项目内相对路径；remotePath 不能含空白 |
| `deploy.preCommand` / `postCommand` | 可选 | 上传前 / 后远程命令（空串视为无） |
| `logPaths` | 可选 | 可 tail 的日志路径列表 |

非法的主机条目会被跳过并在 Output 通道 `ECS` 中给出警告，不影响其余主机。

## 安全与能力说明

| 能力 | 风险 | 用途 |
|---|---|---|
| `process:ssh` | 高 | 唯一通信通道：终端 / tail / 远程命令 / 重启命令 |
| `process:scp` | 高 | 部署上传 |
| `project.read` | 低 | 读取 `.ecstoolkit.json` 与产物路径 |
| `project.write`（可选） | 高 | 仅「Init Config」写模板文件 |
| `storage` | 低 | 记住最近使用的主机 |

- 非交互调用固定追加 `-o BatchMode=yes`：私钥不可用时立即失败，绝不挂起等密码。
- `ecs_exec` 是 MCP 工具中唯一可写操作（`readOnly = false`），Agent 调用会经过 IDE 的 MCP 审批流程。
- 密码登录只在交互终端里可行（系统 ssh 的限制，非本插件限制）。

## 构建

```bash
cargo test                      # 单元测试
openidea-plugin build .         # 构建 dist/plugin.wasm
openidea-plugin check .         # 宿主校验
openidea-plugin link .          # 开发模式加载到本地 OpenIDEA（Settings › Plugins）
```

## 已知限制

- 产物超过运行截止时间的超大文件建议走交互终端手动 scp（一次调用最长受插件调用 deadline 约束）。
- scp 的本地路径在 Windows 下若为绝对路径（`C:/...`），部分 OpenSSH 版本会误判为远程主机；插件对相对路径自动加 `./` 前缀规避，绝对路径请改用相对路径。
