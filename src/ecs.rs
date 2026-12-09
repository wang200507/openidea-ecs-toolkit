//! SSH / scp 包装层与 `.ecstoolkit.json` 配置解析。
//!
//! 所有远程能力都来自 Windows / 系统自带的 OpenSSH 客户端（`ssh`、`scp`），
//! 插件自身不实现任何网络驱动，也不保存凭据：
//! 认证依赖用户本机的 ssh 配置与私钥。
//!
//! 非交互调用（部署 / 远程命令 / 取日志）固定追加 `-o BatchMode=yes`，
//! 未配私钥时立即失败而不是挂起；交互终端不加该选项，可以输密码。

use serde::Deserialize;
use serde_json::Value;

use openidea_plugin::{Error, Project};

/// 一次 ssh / scp 调用的原始结果。
pub struct RawOutput {
    /// `None` 表示进程被信号 / 超时杀死。
    pub status: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl RawOutput {
    /// 非 0 退出码时把 stderr 透传给 IDE 的错误提示。
    pub fn ok(self, what: &str) -> Result<String, Error> {
        match self.status {
            Some(0) => Ok(self.stdout),
            Some(code) => {
                let detail = self.stderr.trim();
                Err(Error::Failed(if detail.is_empty() {
                    format!("{what}：ssh 退出码 {code}")
                } else {
                    format!("{what}：{detail}")
                }))
            }
            None => Err(Error::Failed(format!("{what}：进程被终止（超时或信号）"))),
        }
    }
}

/// 一台 ECS 主机的完整配置。
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct HostConfig {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    #[serde(rename = "identityFile", skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<String>,
    /// 部署配置；None 表示该主机不支持一键部署。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deploy: Option<DeployConfig>,
    /// 可 tail 的远程日志路径。
    #[serde(rename = "logPaths", skip_serializing_if = "Vec::is_empty")]
    pub log_paths: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct DeployConfig {
    /// 本地构建产物路径（建议项目内相对路径，scp 在项目根执行）。
    pub artifact: String,
    /// 远程目标文件完整路径。
    #[serde(rename = "remotePath")]
    pub remote_path: String,
    /// 上传前执行的远程命令（如停服务），可为空。
    #[serde(rename = "preCommand", skip_serializing_if = "Option::is_none")]
    pub pre_command: Option<String>,
    /// 上传后执行的远程命令（如重启服务），可为空。
    #[serde(rename = "postCommand", skip_serializing_if = "Option::is_none")]
    pub post_command: Option<String>,
}

/// 把一台主机追加进 `.ecstoolkit.json` 文本，返回新文本（pretty 格式）。
/// 文本为空 / 缺 hosts 数组时自动补齐；重名主机报错。
pub fn append_host(text: &str, h: &HostConfig) -> Result<String, String> {
    let mut root: Value = if text.trim().is_empty() {
        serde_json::json!({ "hosts": [] })
    } else {
        serde_json::from_str(text).map_err(|e| format!("现有配置不是合法 JSON：{e}"))?
    };
    if !root.is_object() {
        return Err("现有配置根节点必须是 JSON 对象".into());
    }
    let dup = root
        .get("hosts")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .any(|x| x.get("name").and_then(|n| n.as_str()) == Some(h.name.as_str()))
        })
        .unwrap_or(false);
    if dup {
        return Err(format!("已存在同名主机：{}", h.name));
    }
    let val = serde_json::to_value(h).map_err(|e| e.to_string())?;
    match root.get_mut("hosts").and_then(|v| v.as_array_mut()) {
        Some(arr) => arr.push(val),
        None => root["hosts"] = Value::Array(vec![val]),
    }
    Ok(serde_json::to_string_pretty(&root).unwrap_or_default())
}

/// 解析 `.ecstoolkit.json` 文本。
/// 返回 (有效主机列表, 警告列表)；单条主机配置非法时跳过并记警告，不整体失败。
pub fn parse_config(text: &str) -> (Vec<HostConfig>, Vec<String>) {
    let v: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => return (Vec::new(), vec![format!("JSON 解析失败：{e}")]),
    };
    let raw = match v.get("hosts").and_then(|h| h.as_array()) {
        Some(a) => a.clone(),
        None => return (Vec::new(), vec![r#"缺少 "hosts" 数组"#.to_string()]),
    };
    let mut hosts = Vec::new();
    let mut warnings = Vec::new();
    for (i, item) in raw.iter().enumerate() {
        match serde_json::from_value::<RawHost>(item.clone()) {
            Ok(rh) => {
                let disp = rh.name.display().to_string();
                match rh.validate() {
                    Ok(h) => hosts.push(h),
                    Err(e) => warnings.push(format!("hosts[{i}]（{disp}）被跳过：{e}")),
                }
            }
            Err(e) => warnings.push(format!("hosts[{i}] 格式不合法，被跳过：{e}")),
        }
    }
    (hosts, warnings)
}

/// 反序列化用的宽松中间结构。
#[derive(Debug, Deserialize)]
struct RawHost {
    #[serde(default)]
    name: MaybeStr,
    host: MaybeStr,
    #[serde(default)]
    port: Option<u16>,
    #[serde(default)]
    user: Option<String>,
    #[serde(rename = "identityFile", default)]
    identity_file: Option<String>,
    #[serde(default)]
    deploy: Option<RawDeploy>,
    #[serde(rename = "logPaths", default)]
    log_paths: Vec<String>,
}

#[derive(Debug, Deserialize, Default)]
struct MaybeStr(String);

impl MaybeStr {
    fn display(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Deserialize)]
struct RawDeploy {
    artifact: Option<String>,
    #[serde(rename = "remotePath")]
    remote_path: Option<String>,
    #[serde(rename = "preCommand", default)]
    pre_command: Option<String>,
    #[serde(rename = "postCommand", default)]
    post_command: Option<String>,
}

impl RawHost {
    fn validate(self) -> Result<HostConfig, String> {
        let name = self.name.0.trim().to_string();
        let host = self.host.0.trim().to_string();
        if name.is_empty() {
            return Err("缺少 name".into());
        }
        if host.is_empty() {
            return Err("缺少 host".into());
        }
        let deploy = match self.deploy {
            Some(rd) => {
                let artifact = rd.artifact.unwrap_or_default().trim().to_string();
                let remote_path = rd.remote_path.unwrap_or_default().trim().to_string();
                if artifact.is_empty() || remote_path.is_empty() {
                    return Err(format!(
                        "deploy 配置不完整（artifact 与 remotePath 都必填）"
                    ));
                }
                if remote_path.split_whitespace().count() != 1 {
                    return Err("remotePath 不能包含空白字符".into());
                }
                Some(DeployConfig {
                    artifact,
                    remote_path,
                    pre_command: rd.pre_command.filter(|s| !s.trim().is_empty()),
                    post_command: rd.post_command.filter(|s| !s.trim().is_empty()),
                })
            }
            None => None,
        };
        Ok(HostConfig {
            name,
            host,
            port: self.port.filter(|p| *p > 0).unwrap_or(22),
            user: self
                .user
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "root".to_string()),
            identity_file: self.identity_file.filter(|s| !s.trim().is_empty()),
            deploy,
            log_paths: self
                .log_paths
                .into_iter()
                .filter(|s| !s.trim().is_empty())
                .collect(),
        })
    }
}

/// ssh 命令的公共参数。`interactive=false` 时追加 BatchMode，
/// 未配密钥立即失败而不是挂在密码提示上。
pub fn ssh_common(h: &HostConfig, interactive: bool) -> Vec<String> {
    let mut a = vec![
        "-p".to_string(),
        h.port.to_string(),
        "-o".to_string(),
        "ConnectTimeout=10".to_string(),
    ];
    if let Some(k) = &h.identity_file {
        a.push("-i".into());
        a.push(k.clone());
        a.push("-o".into());
        a.push("IdentitiesOnly=yes".into());
    }
    if !interactive {
        a.push("-o".into());
        a.push("BatchMode=yes".into());
    }
    a
}

/// `user@host` 目标串。
pub fn target(h: &HostConfig) -> String {
    format!("{}@{}", h.user, h.host)
}

/// `ssh ... user@host "<remote cmd>"` —— 非交互执行远程命令。
pub fn ssh_run_args(h: &HostConfig, remote_cmd: &str) -> Vec<String> {
    let mut a = ssh_common(h, false);
    a.push(target(h));
    a.push(remote_cmd.to_string());
    a
}

/// `scp -P ... <local> user@host:<remote>`。
pub fn scp_args(h: &HostConfig, local: &str, remote_path: &str) -> Vec<String> {
    let mut a = vec![
        "-P".to_string(),
        h.port.to_string(),
        "-o".to_string(),
        "ConnectTimeout=10".to_string(),
        "-o".to_string(),
        "BatchMode=yes".to_string(),
    ];
    if let Some(k) = &h.identity_file {
        a.push("-i".into());
        a.push(k.clone());
        a.push("-o".into());
        a.push("IdentitiesOnly=yes".into());
    }
    a.push(scp_local_arg(local));
    a.push(format!("{}:{remote_path}", target(h)));
    a
}

/// scp 的本地路径参数：相对路径加 `./` 前缀，避免 Windows 盘符
/// `C:/...` 被 scp 当成 `主机:路径` 解析。
pub fn scp_local_arg(path: &str) -> String {
    let p = path.replace('\\', "/");
    let looks_remote_like = {
        let b = p.as_bytes();
        b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic()
    };
    if looks_remote_like || p.starts_with('/') || p.starts_with("./") || p.starts_with("../") {
        p
    } else {
        format!("./{p}")
    }
}

/// `tail -n <lines> -F '<path>'` 远程日志命令（-F 兼容日志轮转）。
pub fn tail_remote_cmd(path: &str, lines: u32) -> String {
    format!("tail -n {lines} -F '{}'", path.replace('\'', "'\\''"))
}

/// init-config 的配置文件模板。
pub const CONFIG_TEMPLATE: &str = r#"{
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
"#;

/// 当前 Unix 秒数（WASI 时钟不可用时返回 0）。
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Unix 秒 → 北京时间 "YYYY-MM-DD HH:MM"（无外部依赖）。
pub fn format_cn(secs: u64) -> String {
    let secs = secs + 8 * 3600;
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    let (h, mi) = (rem / 3600, (rem % 3600) / 60);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02} {h:02}:{mi:02}")
}

/// 天数（自 1970-01-01）→ (年, 月, 日)。Howard Hinnant 的 civil_from_days 算法。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// ssh / scp 调用器。所有命令都在可信项目的根目录下执行。
pub struct Ssh;

impl Ssh {
    fn run(project: &Project, program: &str, args: &[String]) -> Result<RawOutput, Error> {
        let out = project.run_process(program, args, None)?;
        Ok(RawOutput {
            status: out.status,
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }

    /// 非交互执行远程命令。
    pub fn ssh(project: &Project, h: &HostConfig, remote_cmd: &str) -> Result<RawOutput, Error> {
        let args = ssh_run_args(h, remote_cmd);
        Self::run(project, "ssh", &args)
    }

    /// scp 上传。
    pub fn scp(
        project: &Project,
        h: &HostConfig,
        local: &str,
        remote_path: &str,
    ) -> Result<RawOutput, Error> {
        let args = scp_args(h, local, remote_path);
        Self::run(project, "scp", &args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host() -> HostConfig {
        HostConfig {
            name: "prod".into(),
            host: "1.2.3.4".into(),
            port: 2222,
            user: "root".into(),
            identity_file: Some("C:/u/id_ed25519".into()),
            deploy: None,
            log_paths: vec!["/var/log/a.log".into()],
        }
    }

    #[test]
    fn builds_ssh_args() {
        let h = host();
        let a = ssh_run_args(&h, "systemctl status app");
        assert_eq!(
            a,
            vec![
                "-p", "2222",
                "-o", "ConnectTimeout=10",
                "-i", "C:/u/id_ed25519",
                "-o", "IdentitiesOnly=yes",
                "-o", "BatchMode=yes",
                "root@1.2.3.4",
                "systemctl status app",
            ]
        );
    }

    #[test]
    fn interactive_omits_batch_mode() {
        let a = ssh_common(&host(), true);
        assert!(!a.iter().any(|s| s == "BatchMode=yes"));
        let a = ssh_common(&host(), false);
        assert!(a.iter().any(|s| s == "BatchMode=yes"));
    }

    #[test]
    fn builds_scp_args() {
        let a = scp_args(&host(), "target/app.jar", "/opt/app/app.jar");
        assert_eq!(a[0], "-P"); // scp 用大写 P
        assert_eq!(a.last().unwrap(), "root@1.2.3.4:/opt/app/app.jar");
        assert_eq!(a[a.len() - 2], "./target/app.jar");
    }

    #[test]
    fn keeps_absolute_local_paths() {
        assert_eq!(scp_local_arg("C:/x/app.jar"), "C:/x/app.jar");
        assert_eq!(scp_local_arg("/tmp/x"), "/tmp/x");
        assert_eq!(scp_local_arg("dist/a.zip"), "./dist/a.zip");
        assert_eq!(scp_local_arg("..\\out\\b"), "../out/b");
    }

    #[test]
    fn quotes_tail_paths() {
        assert_eq!(
            tail_remote_cmd("/var/log/a log.out", 200),
            "tail -n 200 -F '/var/log/a log.out'"
        );
        assert_eq!(
            tail_remote_cmd("/var/log/it's.log", 10),
            "tail -n 10 -F '/var/log/it'\\''s.log'"
        );
    }

    #[test]
    fn parses_config() {
        let (hosts, w) = parse_config(CONFIG_TEMPLATE);
        assert_eq!(hosts.len(), 1);
        assert!(w.is_empty());
        let h = &hosts[0];
        assert_eq!(h.name, "wangzhy.top");
        assert_eq!(h.port, 22);
        assert_eq!(h.user, "root");
        assert_eq!(h.deploy.as_ref().unwrap().remote_path, "/opt/app/app.jar");
        assert_eq!(h.log_paths, vec!["/var/log/myapp/out.log"]);
    }

    #[test]
    fn skips_invalid_hosts_with_warnings() {
        let text = r#"{"hosts":[
            {"name":"","host":"1.1.1.1"},
            {"name":"ok","host":"2.2.2.2"},
            {"name":"bad-deploy","host":"3.3.3.3","deploy":{"artifact":"a.jar"}}
        ]}"#;
        let (hosts, w) = parse_config(text);
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].name, "ok");
        assert_eq!(hosts[0].port, 22); // 默认端口
        assert_eq!(hosts[0].user, "root");
        assert_eq!(w.len(), 2);
    }

    #[test]
    fn rejects_bad_json() {
        let (hosts, w) = parse_config("not json");
        assert!(hosts.is_empty());
        assert_eq!(w.len(), 1);
    }

    #[test]
    fn appends_host_to_template() {
        let h = host();
        let out = append_host(CONFIG_TEMPLATE, &h).unwrap();
        let (hosts, w) = parse_config(&out);
        assert_eq!(hosts.len(), 2);
        assert!(w.is_empty());
        assert_eq!(hosts[1].name, "prod");
        assert_eq!(hosts[1].identity_file.as_deref(), Some("C:/u/id_ed25519"));
    }

    #[test]
    fn appends_to_empty_text() {
        let h = host();
        let out = append_host("", &h).unwrap();
        assert!(out.contains("hosts"));
        assert_eq!(parse_config(&out).0.len(), 1);
    }

    #[test]
    fn rejects_duplicate_names() {
        let h = host();
        let out = append_host(CONFIG_TEMPLATE, &h).unwrap();
        let h2 = HostConfig { name: "wangzhy.top".into(), ..host() };
        assert!(append_host(&out, &h2).is_err());
    }

    #[test]
    fn append_skips_empty_fields() {
        let h = HostConfig { name: "x".into(), host: "1.1.1.1".into(), ..Default::default() };
        let out = append_host("", &h).unwrap();
        assert!(!out.contains("identityFile"));
        assert!(!out.contains("logPaths"));
        assert!(!out.contains("deploy"));
        assert_eq!(parse_config(&out).0[0].port, 22);
    }

    #[test]
    fn formats_beijing_time() {
        // 2026-12-09 16:30 北京时间 = 08:30 UTC
        assert_eq!(format_cn(1_796_805_000), "2026-12-09 16:30");
        // 2000-02-29 存在（闰年）；epoch 附近为 1970-01-01
        assert_eq!(format_cn(951_782_400), "2000-02-29 08:00");
        assert_eq!(format_cn(0), "1970-01-01 08:00");
    }
}
