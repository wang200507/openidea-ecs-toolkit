//! ECS Toolkit — 阿里云 ECS 部署与运维工具包。
//!
//! 功能：
//! 1. 「ECS」工具窗口：主机树（终端 / 日志 / 部署入口），配置来自项目根的
//!    `.ecstoolkit.json`；
//! 2. Open SSH Terminal：交互式 ssh 终端（支持密码 / 私钥 / agent）；
//! 3. Tail Remote Logs：`tail -n N -F` 持续日志（终端页持续输出，兼容轮转）；
//! 4. Deploy Artifact：scp 上传构建产物 + 上传前后执行远程命令（重启服务）；
//! 5. Exec Remote Command：一次性远程命令，输出进 Output 通道；
//! 6. MCP 工具：ecs_list_hosts / ecs_exec / ecs_logs，供 IDE 内置 Agent 使用。
//!
//! 安全边界：非交互调用固定 `-o BatchMode=yes`；插件不保存任何凭据。

mod ecs;

use ecs::{
    HostConfig, Ssh, CONFIG_TEMPLATE, append_host, format_cn, now_secs, parse_config, ssh_common,
    tail_remote_cmd, target,
};

use openidea_plugin::{
    host, register_plugin, Error, Invocation, McpProvider, NotificationLevel, PickItem, Plugin,
};
use openidea_plugin::views::{Body, Button, TreeItem, View, ViewEvent, Views};

use serde_json::{json, Value};

const OUTPUT_CHANNEL: &str = "ECS";
const CONFIG_FILE: &str = ".ecstoolkit.json";
const STORAGE_LAST_HOST: &str = "lastHost";

pub struct EcsPlugin {
    /// 缓存的主机列表（render / 命令时按需重读配置文件）。
    hosts: Vec<HostConfig>,
    /// 最近一次使用的主机名（storage 持久化）。
    last_host: Option<String>,
    /// 正在部署的主机（deploy 内层设置，外层读取后清除，用于记录历史）。
    deploying_host: Option<String>,
}

impl Default for EcsPlugin {
    fn default() -> Self {
        Self {
            hosts: Vec::new(),
            last_host: None,
            deploying_host: None,
        }
    }
}

impl EcsPlugin {
    /// 重读项目根的 .ecstoolkit.json。
    fn reload(&mut self, ctx: &Invocation) -> Result<(), Error> {
        let project = ctx.project().ok_or("请先打开一个项目")?;
        match project.read_file(CONFIG_FILE) {
            Ok(text) => {
                let (hosts, warnings) = parse_config(&text);
                if !warnings.is_empty() {
                    host::output_append(
                        OUTPUT_CHANNEL,
                        &format!("# 配置警告\n- {}\n", warnings.join("\n- ")),
                    )?;
                }
                self.hosts = hosts;
            }
            Err(_) => {
                self.hosts = Vec::new();
            }
        }
        if self.last_host.is_none() {
            self.last_host = host::storage::get(STORAGE_LAST_HOST)?;
        }
        Ok(())
    }

    fn host(&self, name: &str) -> Result<&HostConfig, Error> {
        self.hosts
            .iter()
            .find(|h| h.name == name)
            .ok_or_else(|| {
                Error::NotFound(format!(
                    "主机不存在或已刷新：{name}（请检查 {CONFIG_FILE}）"
                ))
            })
    }

    /// 选择一台主机：单主机直接用，多主机弹选择器；返回其名字。
    fn choose_host(&mut self, ctx: &Invocation, purpose: &str) -> Result<String, Error> {
        if self.hosts.is_empty() {
            self.reload(ctx)?;
        }
        if self.hosts.is_empty() {
            return Err(Error::Failed(format!(
                "还没有主机配置：先运行「ECS Toolkit: Init Config File」生成 {CONFIG_FILE} 并填写"
            )));
        }
        // 最近用过的主机排最前。
        if let Some(last) = &self.last_host {
            if let Some(pos) = self.hosts.iter().position(|h| &h.name == last) {
                if pos > 0 {
                    let h = self.hosts.remove(pos);
                    self.hosts.insert(0, h);
                }
            }
        }
        let name = if self.hosts.len() == 1 {
            self.hosts[0].name.clone()
        } else {
            let items: Vec<PickItem> = self
                .hosts
                .iter()
                .map(|h| PickItem {
                    key: h.name.clone(),
                    label: h.name.clone(),
                    description: Some(format!("{}:{}", target(h), h.port)),
                })
                .collect();
            host::pick(&format!("{purpose} — 选择主机"), &items)?
                .ok_or("已取消")?
        };
        self.last_host = Some(name.clone());
        let _ = host::storage::set(STORAGE_LAST_HOST, &name);
        Ok(name)
    }

    /// 交互式 SSH 终端（可输密码 / 走 agent）。
    fn open_ssh(&mut self, ctx: &Invocation) -> Result<(), Error> {
        let name = self.choose_host(ctx, "Open SSH Terminal")?;
        let h = self.host(&name)?.clone();
        let mut args = ssh_common(&h, true);
        args.push(target(&h));
        host::open_terminal(&format!("SSH: {}", h.name), "ssh", &args)?;
        Ok(())
    }

    /// 持续日志：pick 日志路径 -> ssh tail -n N -F（终端页持续输出）。
    fn tail_logs(&mut self, ctx: &Invocation) -> Result<(), Error> {
        let name = self.choose_host(ctx, "Tail Remote Logs")?;
        let h = self.host(&name)?.clone();
        let path = if h.log_paths.len() == 1 {
            h.log_paths[0].clone()
        } else if h.log_paths.is_empty() {
            host::input("远程日志文件路径", None)?
                .filter(|s| !s.trim().is_empty())
                .ok_or("已取消")?
        } else {
            let items: Vec<PickItem> = h
                .log_paths
                .iter()
                .map(|p| PickItem {
                    key: p.clone(),
                    label: p.clone(),
                    description: None,
                })
                .collect();
            host::pick(&format!("{} — 选择日志文件", h.name), &items)?
                .ok_or("已取消")?
        };
        let lines = host::setting_number("tail.lines").unwrap_or(200.0) as u32;
        let mut args = ssh_common(&h, false);
        args.push(target(&h));
        args.push(tail_remote_cmd(&path, lines.max(10)));
        host::open_terminal(&format!("Logs: {}", h.name), "ssh", &args)?;
        Ok(())
    }

    /// 一键部署：preCommand -> scp -> postCommand（外层记录部署历史）。
    fn deploy(&mut self, ctx: &Invocation) -> Result<(), Error> {
        let res = self.deploy_inner(ctx);
        if let Some(name) = self.deploying_host.take() {
            match &res {
                Ok(()) => self.push_history(&name, true, "部署成功"),
                Err(e) => self.push_history(&name, false, &format!("{e}")),
            }
        }
        res
    }

    fn deploy_inner(&mut self, ctx: &Invocation) -> Result<(), Error> {
        self.deploying_host = None;
        let name = self.choose_host(ctx, "Deploy Artifact")?;
        let h = self.host(&name)?.clone();
        let d = match &h.deploy {
            Some(d) => d.clone(),
            None => {
                return Err(Error::Failed(format!(
                    "主机「{name}」没有配置 deploy（artifact / remotePath）"
                )))
            }
        };
        self.deploying_host = Some(name.clone());
        if host::setting_bool("deploy.confirm").unwrap_or(true) {
            let ok = host::confirm(
                "部署确认",
                &format!(
                    "把 {} 上传到 {}:{}，然后执行重启命令。\n\n继续部署？",
                    d.artifact,
                    target(&h),
                    d.remote_path
                ),
            )?;
            if !ok {
                return Ok(());
            }
        }
        host::output_clear(OUTPUT_CHANNEL)?;
        host::output_append(
            OUTPUT_CHANNEL,
            &format!(
                "# 部署 {} → {}\n{}: {}\n",
                d.artifact,
                h.name,
                target(&h),
                d.remote_path
            ),
        )?;

        // 1) 上传前命令（如停服务）：失败即中止。
        if let Some(pre) = &d.pre_command {
            host::output_append(OUTPUT_CHANNEL, &format!("\n$ {pre}\n"))?;
            let out = Ssh::ssh(&project_of(ctx)?, &h, pre)?.ok("preCommand")?;
            host::output_append(OUTPUT_CHANNEL, &out)?;
        }

        // 2) scp 上传。
        host::output_append(OUTPUT_CHANNEL, &format!("\n$ scp {} {:?}\n", d.artifact, target(&h)))?;
        Ssh::scp(&project_of(ctx)?, &h, &d.artifact, &d.remote_path)?.ok("scp 上传")?;
        host::output_append(OUTPUT_CHANNEL, "上传完成。\n")?;

        // 3) 上传后命令（如重启服务）。
        if let Some(post) = &d.post_command {
            host::output_append(OUTPUT_CHANNEL, &format!("\n$ {post}\n"))?;
            let out = Ssh::ssh(&project_of(ctx)?, &h, post)?.ok("postCommand")?;
            host::output_append(OUTPUT_CHANNEL, &out)?;
        }

        host::output_reveal(OUTPUT_CHANNEL)?;
        host::notify(
            NotificationLevel::Info,
            "ECS Toolkit",
            &format!("部署完成：{} → {}", d.artifact, h.name),
        );
        Ok(())
    }

    /// 一次性远程命令，输出进 Output 通道。
    fn exec(&mut self, ctx: &Invocation) -> Result<(), Error> {
        let name = self.choose_host(ctx, "Exec Remote Command")?;
        let h = self.host(&name)?.clone();
        let cmd = host::input(&format!("在 {} 上执行的命令", h.name), None)?
            .filter(|s| !s.trim().is_empty())
            .ok_or("已取消")?;
        let out = Ssh::ssh(&project_of(ctx)?, &h, &cmd)?.ok("exec")?;
        host::output_clear(OUTPUT_CHANNEL)?;
        host::output_append(OUTPUT_CHANNEL, &format!("$ ssh {} {:?}\n\n", target(&h), cmd))?;
        host::output_append(OUTPUT_CHANNEL, &out)?;
        host::output_reveal(OUTPUT_CHANNEL)?;
        Ok(())
    }

    /// 生成配置模板（已存在时先确认）。
    fn init_config(&mut self, ctx: &Invocation) -> Result<(), Error> {
        let project = ctx.project().ok_or("请先打开一个项目")?;
        if project.exists(CONFIG_FILE)? {
            let ok = host::confirm(
                "配置文件已存在",
                &format!("{CONFIG_FILE} 已存在，用模板覆盖它？（现有内容将丢失）"),
            )?;
            if !ok {
                return Ok(());
            }
        }
        project.write_file(CONFIG_FILE, CONFIG_TEMPLATE)?;
        host::notify(
            NotificationLevel::Info,
            "ECS Toolkit",
            &format!("已生成 {CONFIG_FILE}，请编辑主机信息后 Refresh Hosts。"),
        );
        self.reload(ctx)?;
        host::refresh_view("hosts");
        Ok(())
    }

    /// 表单式添加主机：逐项输入 -> 追加进 .ecstoolkit.json -> 刷新树。
    fn add_host(&mut self, ctx: &Invocation) -> Result<(), Error> {
        let project = ctx.project().ok_or("请先打开一个项目")?;
        let existing = if project.exists(CONFIG_FILE)? {
            project.read_file(CONFIG_FILE)?
        } else {
            String::new()
        };
        let default_name = format!("server-{}", existing.matches("\"name\"").count() + 1);
        let name = host::input("主机显示名", Some(&default_name))?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or("已取消")?;
        let addr = host::input("主机地址（IP 或域名）", None)?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .ok_or("已取消")?;
        let port_s = host::input("SSH 端口", Some("22"))?.ok_or("已取消")?;
        let port: u16 = port_s
            .trim()
            .parse()
            .map_err(|_| Error::Invalid(format!("端口不合法：{port_s}（应为 1–65535）")))?;
        let user = host::input("登录用户", Some("root"))?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "root".to_string());
        let identity = host::input("私钥路径（留空用 ssh 默认认证 / agent）", None)?
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let h = HostConfig {
            name,
            host: addr,
            port,
            user,
            identity_file: identity,
            deploy: None,
            log_paths: vec![],
        };
        let new_text = append_host(&existing, &h).map_err(Error::Failed)?;
        project.write_file(CONFIG_FILE, &new_text)?;
        self.reload(ctx)?;
        host::refresh_view("hosts");
        host::notify(
            NotificationLevel::Info,
            "ECS Toolkit",
            &format!(
                "已添加主机「{}」。部署 / 日志配置可在 {CONFIG_FILE} 中补充（右键主机 → 编辑配置）。",
                h.name
            ),
        );
        Ok(())
    }

    /// 在编辑器中打开 .ecstoolkit.json（不存在时先生成模板）。
    fn edit_config(&mut self, ctx: &Invocation) -> Result<(), Error> {
        let project = ctx.project().ok_or("请先打开一个项目")?;
        if !project.exists(CONFIG_FILE)? {
            project.write_file(CONFIG_FILE, CONFIG_TEMPLATE)?;
        }
        host::open_location(CONFIG_FILE, 0, 0)?;
        Ok(())
    }

    /// 记录一条部署历史（每主机最多保留 3 条，存 storage）。
    fn push_history(&self, name: &str, ok: bool, note: &str) {
        let key = format!("hist:{name}");
        let mut arr: Vec<Value> = host::storage::get(&key)
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        arr.insert(0, json!({ "time": format_cn(now_secs()), "ok": ok, "note": note }));
        arr.truncate(3);
        let _ = host::storage::set(&key, &serde_json::to_string(&arr).unwrap_or_default());
    }

    /// 读取某主机最近的部署历史（无记录返回 None）。
    fn last_history(&self, name: &str) -> Option<(String, bool, String)> {
        let s = host::storage::get(&format!("hist:{name}")).ok().flatten()?;
        let arr: Vec<Value> = serde_json::from_str(&s).ok()?;
        let first = arr.first()?;
        Some((
            first.get("time")?.as_str()?.to_string(),
            first.get("ok")?.as_bool()?,
            first.get("note")?.as_str()?.to_string(),
        ))
    }

    /// 插件设置页（Settings › Plugins › ECS Toolkit）。
    fn open_preferences(&mut self) -> Result<(), Error> {
        host::open_settings(None)?;
        Ok(())
    }

    /// 关于。
    fn about(&mut self) -> Result<(), Error> {
        host::notify(
            NotificationLevel::Info,
            "ECS Toolkit",
            &format!(
                "ECS Toolkit v{} — 阿里云 ECS 部署与运维工具包\nSSH 终端 · 日志 tail · 一键部署 · 部署历史 · MCP 工具\n\n所有远程操作走本机 OpenSSH，插件不保存任何凭据。",
                env!("CARGO_PKG_VERSION")
            ),
        );
        Ok(())
    }
}

/// 每个动作独立取 project（借用检查友好）。
fn project_of(ctx: &Invocation) -> Result<openidea_plugin::Project, Error> {
    Ok(ctx.project().ok_or("请先打开一个项目")?)
}

impl Plugin for EcsPlugin {
    fn run_command(
        &mut self,
        id: &str,
        ctx: &Invocation,
        _arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        match id {
            "refresh" => {
                self.reload(ctx)?;
                host::refresh_view("hosts");
                host::notify(
                    NotificationLevel::Info,
                    "ECS Toolkit",
                    &format!("已重读 {}，共 {} 台主机。", CONFIG_FILE, self.hosts.len()),
                );
                Ok(None)
            }
            "init-config" => self.init_config(ctx).map(|_| None),
            "add-host" => self.add_host(ctx).map(|_| None),
            "edit-config" => self.edit_config(ctx).map(|_| None),
            "open-ssh" => self.open_ssh(ctx).map(|_| None),
            "tail-logs" => self.tail_logs(ctx).map(|_| None),
            "deploy" => self.deploy(ctx).map(|_| None),
            "exec" => self.exec(ctx).map(|_| None),
            "preferences" => self.open_preferences().map(|_| None),
            "user-guide" => {
                host::open_url("https://github.com/wang200507/openidea-ecs-toolkit")?;
                Ok(None)
            }
            "about" => self.about().map(|_| None),
            _ => Err(Error::NotFound(format!("command {id}"))),
        }
    }
}

impl Views for EcsPlugin {
    fn render(
        &mut self,
        _view: &str,
        _viewport: Option<openidea_plugin::views::Viewport>,
        ctx: &Invocation,
    ) -> Result<View, Error> {
        if let Err(e) = self.reload(ctx) {
            return Ok(View::new(Body::Message(format!("读取配置失败：{e}")))
                .button(Button::new("refresh", "Refresh")));
        }
        if self.hosts.is_empty() {
            return Ok(View::new(Body::Message(format!(
                "还没有主机。\n\n点「添加主机」按提示创建（SSH 终端 / 日志 / 部署都基于它），\n或「初始化配置」生成带完整部署示例的 {CONFIG_FILE} 模板。"
            )))
            .button(Button::new("add", "添加主机").icon("add"))
            .button(Button::new("init", "初始化配置").icon("settings"))
            .button(Button::new("refresh", "刷新").icon("refresh")));
        }
        let mut items: Vec<TreeItem> = Vec::new();
        for h in &self.hosts {
            let key = format!("host:{}", h.name);
            // 主机节点：名称 + 副行（user@host:port），点击 = 打开 SSH 终端。
            items.push(
                TreeItem::new(&key, &h.name)
                    .detail(&format!("{}:{}", target(h), h.port))
                    .expandable(true),
            );
            items.push(
                TreeItem::new(&format!("term:{}", h.name), "SSH 终端")
                    .icon("terminal")
                    .detail("交互式连接，可输密码")
                    .parent(&key),
            );
            for (i, p) in h.log_paths.iter().enumerate() {
                let file = p.rsplit(['/', '\\']).next().unwrap_or(p);
                items.push(
                    TreeItem::new(&format!("log:{}:{i}", h.name), &format!("日志 · {file}"))
                        .icon("text")
                        .detail(p)
                        .parent(&key),
                );
            }
            if let Some(d) = &h.deploy {
                items.push(
                    TreeItem::new(
                        &format!("deploy:{}", h.name),
                        &format!("部署 · {}", d.artifact),
                    )
                    .icon("run")
                    .detail(&format!("→ {}:{}", target(h), d.remote_path))
                    .parent(&key),
                );
            }
            if let Some((time, ok, note)) = self.last_history(&h.name) {
                items.push(
                    TreeItem::new(
                        &format!("hist:{}", h.name),
                        &format!("部署历史 · {}", time),
                    )
                    .icon(if ok { "run" } else { "remove" })
                    .detail(&note)
                    .parent(&key),
                );
            }
        }
        Ok(View::new(Body::Tree(items))
            .button(Button::new("add", "添加主机").icon("add"))
            .button(Button::new("edit", "编辑配置").icon("settings"))
            .button(Button::new("refresh", "刷新").icon("refresh")))
    }

    fn handle(
        &mut self,
        _view: &str,
        event: ViewEvent,
        ctx: &Invocation,
    ) -> Result<(), Error> {
        // 点击节点直接执行对应动作；host / term 节点 = 打开终端。
        if let ViewEvent::Activate(key) = &event {
            let key = key.to_string();
            let result = if let Some(name) = key.strip_prefix("host:") {
                let name = name.split("::").next().unwrap_or(name).to_string();
                self.last_host = Some(name.clone());
                self.open_ssh(ctx)
            } else if let Some(name) = key.strip_prefix("term:") {
                self.last_host = Some(name.to_string());
                self.open_ssh(ctx)
            } else if let Some(rest) = key.strip_prefix("log:") {
                // log:<name>:<index>
                let (name, idx) = match rest.rsplit_once(':') {
                    Some(v) => v,
                    None => return Ok(()),
                };
                let valid = self
                    .host(name)
                    .ok()
                    .and_then(|h| h.log_paths.get(idx.parse::<usize>().unwrap_or(usize::MAX)))
                    .is_some();
                if valid {
                    self.tail_logs_for(ctx, name)?;
                }
                Ok(())
            } else if let Some(name) = key.strip_prefix("deploy:") {
                self.last_host = Some(name.to_string());
                self.deploy(ctx)
            } else {
                Ok(())
            };
            result?;
        }
        match event {
            ViewEvent::Button(id) if id == "refresh" => {
                self.reload(ctx)?;
                host::refresh_view("hosts");
            }
            ViewEvent::Button(id) if id == "add" => {
                self.add_host(ctx)?;
            }
            ViewEvent::Button(id) if id == "edit" => {
                self.edit_config(ctx)?;
            }
            ViewEvent::Button(id) if id == "init" => {
                self.init_config(ctx)?;
            }
            _ => {}
        }
        Ok(())
    }
}

impl EcsPlugin {
    /// 对指定主机 tail 日志（树节点入口，跳过主机选择）。
    fn tail_logs_for(&mut self, _ctx: &Invocation, name: &str) -> Result<(), Error> {
        self.last_host = Some(name.to_string());
        let h = self.host(name)?.clone();
        let path = if h.log_paths.len() == 1 {
            h.log_paths[0].clone()
        } else {
            let items: Vec<PickItem> = h
                .log_paths
                .iter()
                .map(|p| PickItem {
                    key: p.clone(),
                    label: p.clone(),
                    description: None,
                })
                .collect();
            host::pick(&format!("{} — 选择日志文件", h.name), &items)?
                .ok_or("已取消")?
        };
        let lines = host::setting_number("tail.lines").unwrap_or(200.0) as u32;
        let mut args = ssh_common(&h, false);
        args.push(target(&h));
        args.push(tail_remote_cmd(&path, lines.max(10)));
        host::open_terminal(&format!("Logs: {}", h.name), "ssh", &args)?;
        Ok(())
    }
}

impl McpProvider for EcsPlugin {
    fn call(&mut self, tool: &str, arguments: &str, ctx: &Invocation) -> Result<String, Error> {
        let project = ctx.project().ok_or("ECS Toolkit 需要已连接的项目上下文")?;
        let args: Value = serde_json::from_str(arguments)
            .map_err(|e| Error::Invalid(format!("参数不是合法 JSON：{e}")))?;
        self.reload(ctx)?;
        match tool {
            "ecs_list_hosts" => {
                let list: Vec<Value> = self
                    .hosts
                    .iter()
                    .map(|h| {
                        json!({
                            "name": h.name,
                            "target": target(h),
                            "port": h.port,
                            "deployable": h.deploy.is_some(),
                            "log_paths": h.log_paths,
                        })
                    })
                    .collect();
                Ok(serde_json::to_string_pretty(&list).unwrap_or_default())
            }
            "ecs_exec" => {
                let name = args
                    .get("host")
                    .and_then(|v| v.as_str())
                    .ok_or(Error::Invalid("缺少 host 参数".into()))?;
                let cmd = args
                    .get("command")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .ok_or(Error::Invalid("缺少 command 参数".into()))?;
                let h = self.host(name)?.clone();
                Ssh::ssh(&project, &h, cmd)?.ok("ecs_exec")
            }
            "ecs_logs" => {
                let name = args
                    .get("host")
                    .and_then(|v| v.as_str())
                    .ok_or(Error::Invalid("缺少 host 参数".into()))?;
                let h = self.host(name)?.clone();
                let path = args
                    .get("path")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .or_else(|| h.log_paths.first().cloned())
                    .ok_or(Error::Invalid("缺少 path 参数且主机未配置 logPaths".into()))?;
                let lines = args
                    .get("lines")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(100)
                    .clamp(1, 2000) as u32;
                Ssh::ssh(&project, &h, &tail_remote_cmd(&path, lines))?.ok("ecs_logs")
            }
            _ => Err(Error::NotFound(format!("tool {tool}"))),
        }
    }
}

register_plugin!(EcsPlugin, views, mcp);
