mod backup;
mod cloud_backup;
mod config;
mod update_policy;
mod release_source;
mod db;
mod domains;
mod notify;
mod plugin_mgr;
#[allow(dead_code)]
mod port;
#[cfg(target_os = "linux")]
mod privilege;
mod runner;
mod scheduler;
mod store;
#[cfg(target_os = "linux")]
mod updater;
#[cfg(windows)]
mod tray;
mod vault;
mod web;

use anyhow::{anyhow, Result};
use base64::Engine;
use clap::{Parser, Subcommand};
use config::AppConfig;
use db::Database;
use notify::Notifier;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use store::KvStore;
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(
    name = "sichen",
    version,
    arg_required_else_help = true,
    about = "SiChen Panel (司辰面板) — Lightweight Rust task automation with QuickJS, exec plugins, SQLite, and Web UI"
)]
struct Cli {
    /// Path to config.toml (optional; defaults are used if missing)
    #[arg(short, long, default_value = "config.toml", global = true)]
    config: PathBuf,

    /// Linux service UID:GID, required for root if checkin-hub is absent.
    #[cfg(target_os = "linux")]
    #[arg(long, global = true, value_name = "UID:GID")]
    run_as: Option<String>,

    /// Print the release verification key embedded in this build.
    #[arg(long, exclusive = true)]
    print_update_key: bool,

    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Run the Windows panel with a notification-area icon
    #[cfg(windows)]
    Tray {
        /// Start with the log window hidden
        #[arg(long)]
        silent: bool,
    },
    /// Run daemon with built-in cron scheduler and Web UI
    Daemon {
        /// Bind address for Web UI
        #[arg(long, default_value = "0.0.0.0")]
        host: String,
        /// Override global.port for the Web UI
        #[arg(short, long, value_parser = clap::value_parser!(u16).range(1..))]
        port: Option<u16>,
    },
    /// Run a specific task by name, or all enabled tasks if omitted
    Run {
        /// Optional task name (matches task name or plugin)
        task: Option<String>,
        /// Skip routine notifications (security alerts still apply)
        #[arg(long)]
        no_notify: bool,
    },
    /// List configured tasks and their next scheduled run time
    List,
    /// Manage QuickJS plugins
    Plugin {
        #[command(subcommand)]
        action: PluginAction,
    },
    /// Back up existing data before a managed reinstallation
    #[command(hide = true)]
    BackupBeforeInstall,
    /// Display the full MIT-No-Claude 2.0 license
    License,
    /// Generate a cloud backup encryption identity and print its public recipient
    BackupKeygen { key: PathBuf },
    /// Decrypt an encrypted backup into a tar.gz archive
    BackupDecrypt { key: PathBuf, input: PathBuf, output: PathBuf },
    /// Restore into a new private directory. Password backups prompt on the terminal or read one line from stdin. Use --key only for legacy backups.
    BackupRestore {
        input: PathBuf,
        output: PathBuf,
        #[arg(long)]
        key: Option<PathBuf>,
        #[arg(long)]
        sha256: Option<String>,
    },
    /// Generate a starter config.toml in the current directory
    Init,
}

#[derive(Subcommand)]
enum PluginAction {
    /// List installed plugins in plugins_dir
    List,
    /// Install or update a single .js plugin from a URL
    Add {
        /// Raw URL to a .js plugin file
        url: String,
        /// Optional local plugin name (e.g. smzdm)
        #[arg(short, long)]
        name: Option<String>,
    },
}

const STARTER_CONFIG: &str = include_str!("../config.example.toml");

fn load_or_default_config(path: &PathBuf) -> Result<AppConfig> {
    if path.try_exists()? {
        AppConfig::load(path)
    } else {
        Ok(AppConfig {
            global: Default::default(),
            notify: Default::default(),
            tasks: Vec::new(),
        })
    }
}

fn embedded_update_key(key: Option<&str>) -> Result<(&str, &str)> {
    let key = key.ok_or_else(|| anyhow!("this build has no embedded update key"))?;
    let mut lines = key.split_terminator('\n');
    let comment = lines.next().unwrap_or_default();
    let public_key = lines.next().unwrap_or_default();
    let valid_comment = comment
        .strip_prefix("untrusted comment: ")
        .is_some_and(|text| !text.is_empty() && !text.chars().any(char::is_control));
    let valid_key = public_key.len() == 56
        && base64::engine::general_purpose::STANDARD
            .decode(public_key)
            .is_ok_and(|key| key.len() == 42 && key.starts_with(b"Ed"));
    anyhow::ensure!(
        valid_comment && valid_key && lines.next().is_none(),
        "invalid embedded usign public key"
    );
    Ok((comment, public_key))
}

fn main() -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        let mut args = std::env::args_os().skip(1);
        if args.next().is_some_and(|arg| arg == "maintenance") {
            let args = args
                .map(|arg| {
                    arg.into_string()
                        .map_err(|_| anyhow!("invalid maintenance argument"))
                })
                .collect::<Result<Vec<_>>>()?;
            let code = updater::run(&args)?;
            if code != 0 {
                std::process::exit(i32::from(code));
            }
            return Ok(());
        }
    }
    let mut cli = Cli::parse();
    if cli.print_update_key {
        anyhow::ensure!(
            cli.command.is_none(),
            "--print-update-key cannot be used with a command"
        );
        let (comment, key) = embedded_update_key(option_env!("CHECKIN_RELEASE_PUBLIC_KEY"))?;
        println!("{comment}\n{key}");
        return Ok(());
    }
    let command = cli
        .command
        .take()
        .ok_or_else(|| anyhow!("a subcommand is required"))?;
    #[cfg(windows)]
    if let Commands::Tray { silent } = command {
        let result = tray::start(cli, silent);
        if let Err(err) = &result {
            tray::alert(&format!("启动失败，服务已停止。\n{err}"));
        }
        return result;
    }
    if matches!(command, Commands::License) {
        print!("{}", include_str!("../LICENSE"));
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    privilege::apply(cli.run_as.as_deref())?;
    #[cfg(target_os = "linux")]
    if let Commands::Daemon { host, port } = &command {
        if let Some(code) = updater::supervisor::personal(host, *port, &cli.config)? {
            std::process::exit(code.into());
        }
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(run(cli, command))
}

async fn run(cli: Cli, command: Commands) -> Result<()> {
    match command {
        #[cfg(windows)]
        Commands::Tray { .. } => unreachable!(),
        Commands::BackupRestore { input, output, key, sha256 } => {
            cloud_backup::restore(&input, &output, key.as_deref(), sha256.as_deref())
        }
        Commands::BackupKeygen { key } => {
            println!("{}", cloud_backup::keygen(&key)?);
            Ok(())
        }
        Commands::BackupDecrypt { key, input, output } => {
            cloud_backup::decrypt(&key, &input, &output)
        }
        Commands::BackupBeforeInstall => tokio::task::spawn_blocking(move || {
            let cfg = load_or_default_config(&cli.config)?;
            let data = &cfg.global.data_dir;
            match std::fs::symlink_metadata(data.join("checkin.db")) {
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(error) => return Err(error.into()),
            }
            let (mode, keep) = vault::read_update_retention(data)?;
            let archive = backup::create(&cli.config, data, &cfg.global.plugins_dir, &mode, keep)?;
            println!("已创建升级前备份：{}", archive.display());
            Ok(())
        }).await?,
        Commands::License => unreachable!("handled before runtime initialization"),
        Commands::Init => {
            if cli.config.exists() {
                return Err(anyhow!(
                    "{} already exists; refusing to overwrite",
                    cli.config.display()
                ));
            }
            std::fs::write(&cli.config, STARTER_CONFIG)?;
            println!("Created {}", cli.config.display());
            Ok(())
        }
        Commands::Daemon { host, port } => {
            let cfg = Arc::new(load_or_default_config(&cli.config)?);
            let port = port.unwrap_or(cfg.global.port);
            let db = Database::open(&cfg.global.data_dir)?;
            db.seed_from_config(&cfg)?;
            let kv = KvStore::open(&cfg.global.data_dir)?;
            scheduler::run_daemon(cfg, db, kv, host, port, cli.config).await
        }
        Commands::Run { task, no_notify } => {
            let cfg = load_or_default_config(&cli.config)?;
            let db = Database::open(&cfg.global.data_dir)?;
            db.seed_from_config(&cfg)?;
            let kv = KvStore::open(&cfg.global.data_dir)?;
            let notify_cfg = db.get_notify_config(&cfg.notify);
            let notifier = Notifier::new(notify_cfg);

            let db_tasks = db.list_tasks()?;
            let targets: Vec<_> = match task {
                Some(ref name) => db_tasks
                    .into_iter()
                    .filter(|t| t.name == *name || t.plugin.as_deref() == Some(name.as_str()))
                    .collect(),
                None => db_tasks.into_iter().filter(|t| t.enabled).collect(),
            };

            if targets.is_empty() {
                return Err(anyhow!("no matching tasks found"));
            }

            for dt in targets {
                let started = Instant::now();
                let results = scheduler::execute_saved_task(&dt, &cfg, &cli.config, &db, &kv, None).await?;
                let dur_ms = started.elapsed().as_millis() as i64;
                let all_ok = results.iter().all(|r| r.ok);
                let (title, body) = runner::format_notification(&dt.name, &results);
                let output = crate::runner::format_run_log(&body, &results);
                let _ = db.record_run(Some(dt.id), &dt.name, all_ok, dur_ms, &title, &output);
                println!("{title}\n{output}\n");
                let wants_notification = if all_ok {
                    dt.notify_success
                } else {
                    dt.notify_failure
                };
                if runner::has_security_alert(&results) || (!no_notify && wants_notification) {
                    notifier.send(&title, &body).await;
                }
            }
            Ok(())
        }
        Commands::List => {
            let cfg = load_or_default_config(&cli.config)?;
            let db = Database::open(&cfg.global.data_dir)?;
            db.seed_from_config(&cfg)?;
            let tz: chrono_tz::Tz = cfg
                .global
                .timezone
                .parse()
                .unwrap_or(chrono_tz::Asia::Shanghai);
            let now = chrono::Utc::now().with_timezone(&tz);

            println!(
                "{:<20} {:<8} {:<16} {:<10} {}",
                "NAME", "TYPE", "CRON", "LABEL", "NEXT RUN"
            );
            for t in db.list_tasks()? {
                let next_str = scheduler::parse_cron(&t.cron)
                    .ok()
                    .and_then(|s| s.after(&now).next())
                    .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
                    .unwrap_or_else(|| "invalid cron".to_string());
                let state = if t.enabled { "" } else { " (disabled)" };
                println!(
                    "{:<20} {:<8} {:<16} {:<10} {}{}",
                    t.name, t.task_type, t.cron, t.labels, next_str, state
                );
            }
            Ok(())
        }
        Commands::Plugin { action } => {
            let plugins_dir = load_or_default_config(&cli.config)
                .map(|c| c.global.plugins_dir)
                .unwrap_or_else(|_| PathBuf::from("plugins"));

            match action {
                PluginAction::List => {
                    let list = plugin_mgr::list_plugins(&plugins_dir)?;
                    if list.is_empty() {
                        println!("No plugins found in {}", plugins_dir.display());
                    } else {
                        println!("{:<16} {:<20} {:<16} {}", "NAME", "TITLE", "CRON", "FIELDS");
                        for p in list {
                            println!(
                                "{:<16} {:<20} {:<16} {}",
                                p.name,
                                p.title,
                                p.cron.as_deref().unwrap_or("-"),
                                if p.fields.is_empty() {
                                    "-".to_string()
                                } else {
                                    p.fields.join(", ")
                                }
                            );
                        }
                    }
                    Ok(())
                }
                PluginAction::Add { url, name } => {
                    use std::io::Write;

                    let (filename, source) =
                        plugin_mgr::fetch_plugin(&url, name.as_deref()).await?;
                    plugin_mgr::script_path(&plugins_dir, &filename)?;
                    let domains = domains::parse(&source)?;
                    println!("插件：{filename}");
                    println!("请求访问的域名：");
                    if domains.is_empty() {
                        println!("  无");
                    }
                    for domain in domains {
                        println!("  {domain}");
                    }
                    print!("输入 yes 确认安装：");
                    std::io::stdout().flush()?;
                    let mut answer = String::new();
                    std::io::stdin().read_line(&mut answer)?;
                    anyhow::ensure!(answer.trim() == "yes", "已取消安装");
                    let dest = plugin_mgr::write_script(&plugins_dir, &filename, &source)?;
                    println!("Installed plugin to {}", dest.display());
                    Ok(())
                }
            }
        }
    }
}

#[cfg(test)]
mod update_key_tests {
    use super::*;

    #[test]
    fn print_update_key_is_a_standalone_flag() {
        let cli = Cli::try_parse_from(["sichen", "--print-update-key"]).unwrap();
        assert!(cli.print_update_key && cli.command.is_none());
        assert!(Cli::try_parse_from(["sichen", "--print-update-key", "key"]).is_err());
        assert!(
            Cli::try_parse_from(["sichen", "--print-update-key", "--config", "key"])
                .is_err()
        );
        assert!(Cli::try_parse_from(["sichen"]).is_err());
    }

    #[test]
    fn requires_two_line_usign_ed25519_public_key() {
        let mut payload = [0; 42];
        payload[..2].copy_from_slice(b"Ed");
        let encoded = base64::engine::general_purpose::STANDARD.encode(payload);
        let valid = format!("untrusted comment: release\n{encoded}\n");
        assert_eq!(
            embedded_update_key(Some(&valid)).unwrap(),
            ("untrusted comment: release", encoded.as_str())
        );
        assert!(embedded_update_key(None).is_err());
        assert!(embedded_update_key(Some(&format!("{valid}extra\n"))).is_err());
        assert!(embedded_update_key(Some(&format!("invalid comment\n{encoded}"))).is_err());
        assert!(embedded_update_key(Some(&valid.replace("RW", "AA"))).is_err());
    }
}
