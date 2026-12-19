mod config;
mod db;
mod domains;
mod notify;
mod plugin_mgr;
#[cfg(target_os = "linux")]
mod privilege;
mod runner;
mod scheduler;
mod store;
mod vault;
mod web;

use anyhow::{anyhow, Result};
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
    name = "checkin-hub-rs",
    version,
    about = "Lightweight unified check-in system in Rust with QuickJS, exec plugins, SQLite, and Web UI"
)]
struct Cli {
    /// Path to config.toml (optional; defaults are used if missing)
    #[arg(short, long, default_value = "config.toml", global = true)]
    config: PathBuf,

    /// Linux service UID:GID, required for root if checkin-hub is absent.
    #[cfg(target_os = "linux")]
    #[arg(long, global = true, value_name = "UID:GID")]
    run_as: Option<String>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run daemon with built-in cron scheduler and Web UI (default port 5700)
    Daemon {
        /// Bind address for Web UI
        #[arg(long, default_value = "0.0.0.0")]
        host: String,
        /// Port for Web UI
        #[arg(short, long, default_value_t = 5700)]
        port: u16,
    },
    /// Run a specific task by name, or all enabled tasks if omitted
    Run {
        /// Optional task name (matches task name or plugin)
        task: Option<String>,
        /// Skip sending notifications (useful for local debugging)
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

fn main() -> Result<()> {
    let cli = Cli::parse();
    #[cfg(target_os = "linux")]
    privilege::apply(cli.run_as.as_deref())?;
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(run(cli))
}

async fn run(cli: Cli) -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    match cli.command {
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
            let db = Database::open(&cfg.global.data_dir)?;
            db.seed_from_config(&cfg)?;
            let kv = KvStore::open(&cfg.global.data_dir)?;
            scheduler::run_daemon(cfg, db, kv, host, port).await
        }
        Commands::Run { task, no_notify } => {
            let cfg = load_or_default_config(&cli.config)?;
            let db = Database::open(&cfg.global.data_dir)?;
            db.seed_from_config(&cfg)?;
            let kv = KvStore::open(&cfg.global.data_dir)?;
            let env_map = db.enabled_env_map().unwrap_or_default();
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
                let tcfg = dt.to_task_config(&cfg);
                let started = Instant::now();
                let results = runner::execute_task(&tcfg, &cfg.global, &kv, &env_map).await?;
                let dur_ms = started.elapsed().as_millis() as i64;
                let all_ok = results.iter().all(|r| r.ok);
                let (title, body) = runner::format_notification(&dt.name, &results);
                let _ = db.record_run(Some(dt.id), &dt.name, all_ok, dur_ms, &title, &body);
                println!("{title}\n{body}\n");
                if !no_notify {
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

                    let (filename, source) = plugin_mgr::fetch_plugin(&url, name.as_deref()).await?;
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
