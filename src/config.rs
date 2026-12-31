use crate::port::{default_port, deserialize_port};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AppConfig {
    #[serde(default)]
    pub global: GlobalConfig,
    #[serde(default)]
    pub notify: NotifyConfig,
    #[serde(default)]
    pub tasks: Vec<TaskConfig>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GlobalConfig {
    #[serde(default = "default_port", deserialize_with = "deserialize_port")]
    pub port: u16,
    #[serde(default = "default_timezone")]
    pub timezone: String,
    #[serde(default = "default_jitter_secs")]
    pub default_jitter_secs: u64,
    #[serde(default = "default_plugins_dir")]
    pub plugins_dir: PathBuf,
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    /// Set to zero for unlimited retention (the default for existing installs).
    #[serde(default)]
    pub max_log_entries: usize,
    #[serde(default)]
    pub lock_plugins: bool,
    #[serde(default)]
    pub exec_file_sandbox: bool,
    #[serde(default)]
    pub plugin_env: Option<HashMap<String, Vec<String>>>,
}

impl Default for GlobalConfig {
    fn default() -> Self {
        Self {
            port: default_port(),
            timezone: default_timezone(),
            default_jitter_secs: default_jitter_secs(),
            plugins_dir: default_plugins_dir(),
            data_dir: default_data_dir(),
            timeout_secs: default_timeout_secs(),
            max_log_entries: 0,
            lock_plugins: false,
            exec_file_sandbox: false,
            plugin_env: None,
        }
    }
}

fn default_timezone() -> String {
    "Asia/Shanghai".to_string()
}
fn default_jitter_secs() -> u64 {
    120
}
fn default_plugins_dir() -> PathBuf {
    PathBuf::from("plugins")
}
fn default_data_dir() -> PathBuf {
    PathBuf::from("data")
}
fn default_timeout_secs() -> u64 {
    60
}
fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct NotifyConfig {
    #[serde(default)]
    pub bark: Option<BarkConfig>,
    #[serde(default)]
    pub wecom: Option<WecomConfig>,
    #[serde(default)]
    pub wecom_app: Option<WecomAppConfig>,
    #[serde(default)]
    pub dingtalk: Option<DingtalkConfig>,
    #[serde(default)]
    pub telegram: Option<TelegramConfig>,
    #[serde(default)]
    pub pushplus: Option<PushplusConfig>,
    #[serde(default)]
    pub serverchan: Option<ServerchanConfig>,
    #[serde(default)]
    pub feishu: Option<FeishuConfig>,
    #[serde(default)]
    pub gotify: Option<GotifyConfig>,
    #[serde(default)]
    pub pushdeer: Option<PushDeerConfig>,
    #[serde(default)]
    pub pushme: Option<PushMeConfig>,
    #[serde(default)]
    pub ntfy: Option<NtfyConfig>,
    #[serde(default)]
    pub wxpusher: Option<WxPusherConfig>,
    #[serde(default)]
    pub webhook: Option<WebhookConfig>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct BarkConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub url: String,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub sound: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WecomConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub webhook_url: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WecomAppConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub corpid: String,
    pub corpsecret: String,
    pub touser: String,
    pub agentid: String,
    #[serde(default)]
    pub origin: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DingtalkConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub webhook_url: String,
    #[serde(default)]
    pub secret: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TelegramConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub bot_token: String,
    pub chat_id: String,
    #[serde(default)]
    pub api_base: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PushplusConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub token: String,
    #[serde(default)]
    pub topic: Option<String>,
    #[serde(default)]
    pub template: Option<String>,
    #[serde(default)]
    pub channel: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ServerchanConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub send_key: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FeishuConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub webhook_url: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GotifyConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub url: String,
    pub token: String,
    #[serde(default)]
    pub priority: Option<i32>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PushDeerConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub key: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PushMeConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub key: String,
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct NtfyConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub url: String,
    pub topic: String,
    #[serde(default)]
    pub token: Option<String>,
    #[serde(default)]
    pub priority: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WxPusherConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub app_token: String,
    #[serde(default)]
    pub uids: Option<String>,
    #[serde(default)]
    pub topic_ids: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WebhookConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub url: String,
    #[serde(default)]
    pub method: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TaskType {
    Js,
    Exec,
}

impl Default for TaskType {
    fn default() -> Self {
        TaskType::Js
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TaskConfig {
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(rename = "type", default)]
    pub task_type: TaskType,
    #[serde(default)]
    pub plugin: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub workdir: Option<PathBuf>,
    pub cron: String,
    #[serde(default)]
    pub jitter_secs: Option<u64>,
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub accounts: Vec<HashMap<String, serde_json::Value>>,
    #[serde(default)]
    pub env: HashMap<String, String>,
}

impl AppConfig {
    /// The deployment owner authorizes a complete command line, never just an executable.
    pub fn permits_exec(&self, name: &str, command: Option<&str>, args: &[String]) -> bool {
        let Some(command) = command.filter(|s| Path::new(s).is_absolute()) else {
            return false;
        };
        self.tasks.iter().any(|task| {
            task.enabled && matches!(task.task_type, TaskType::Exec) && task.name == name
                && task.command.as_deref() == Some(command) && task.args == args
        })
    }

    pub fn load(path: &Path) -> Result<Self> {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read config file: {}", path.display()))?;
        let cfg: AppConfig = toml::from_str(&content)
            .map_err(|_| anyhow::anyhow!("failed to parse TOML config: {}", path.display()))?;
        Ok(cfg)
    }
}

#[test]
fn exec_authorization_requires_an_enabled_local_command_line() {
    let path = if cfg!(windows) { r"C:\tools\demo.exe" } else { "/opt/tools/demo" };
    let mut cfg: AppConfig = toml::from_str(&format!(r#"
        [[tasks]]
        type="exec"
        name="sample"
        command='{path}'
        args=["status"]
        cron="0 8 * * *"
    "#)).unwrap();
    let args = vec!["status".to_owned()];
    assert!(cfg.permits_exec("sample", Some(path), &args));
    assert!(!cfg.permits_exec("sample", Some(path), &[]));
    assert!(!cfg.permits_exec("other", Some(path), &args));
    assert!(!cfg.permits_exec("sample", Some("demo"), &args));
    cfg.tasks[0].enabled = false;
    assert!(!cfg.permits_exec("sample", Some(path), &args));
}
