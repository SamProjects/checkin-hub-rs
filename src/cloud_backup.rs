use crate::{
    backup,
    config::AppConfig,
    db::{Database, DbTask},
};
use age::{secrecy::ExposeSecret, x25519};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};
mod password;
mod remote;

pub static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
const KEY: &str = "backup_stores_v1";
pub const MODULES: &[&str] = &[
    "config",
    "tasks",
    "env",
    "notify",
    "admin",
    "logs",
    "login_logs",
    "plugins",
    "cache",
    "subscriptions",
];

fn new_file(path: &Path) -> Result<File> {
    let mut o = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    Ok(o.write(true).create_new(true).open(path)?)
}
pub fn keygen(path: &Path) -> Result<String> {
    let id = x25519::Identity::generate();
    let mut f = new_file(path)?;
    writeln!(f, "{}", id.to_string().expose_secret())?;
    f.sync_all()?;
    Ok(id.to_public().to_string())
}
fn encrypt(recipient: &str, password: &str, input: &Path, output: &Path) -> Result<()> {
    if !password.is_empty() {
        let mut dest = new_file(output)?;
        password::seal(File::open(input)?, &mut dest, password)?;
        dest.sync_all()?;
        return Ok(());
    }
    let enc = {
        let key = recipient
            .parse::<x25519::Recipient>()
            .map_err(|_| anyhow::anyhow!("恢复公钥无效"))?;
        age::Encryptor::with_recipients(std::iter::once(&key as &dyn age::Recipient))?
    };
    let mut stream = enc.wrap_output(new_file(output)?)?;
    io::copy(&mut File::open(input)?, &mut stream)?;
    stream.finish()?.sync_all()?;
    Ok(())
}
pub fn decrypt(key: &Path, input: &Path, output: &Path) -> Result<()> {
    let id = fs::read_to_string(key)?
        .trim()
        .parse::<x25519::Identity>()
        .map_err(|_| anyhow::anyhow!("无效的恢复私钥"))?;
    let mut stream = age::Decryptor::new(File::open(input)?)?
        .decrypt(std::iter::once(&id as &dyn age::Identity))?;
    let mut f = new_file(output)?;
    if let Err(e) = io::copy(&mut stream, &mut f).and_then(|_| f.sync_all()) {
        drop(f);
        let _ = fs::remove_file(output);
        return Err(e.into());
    }
    Ok(())
}
#[derive(Default, Serialize, Deserialize, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct Store {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub endpoint: String,
    pub user: String,
    pub secret: String,
    pub token: String,
    pub region: String,
    pub bucket: String,
}
#[derive(Default, Serialize, Deserialize)]
pub struct Stores {
    pub recipient: String,
    #[serde(default)]
    passphrase: String,
    #[serde(default)]
    revision: String,
    pub accounts: Vec<Store>,
}
impl Stores {
    pub fn load(db: &Database) -> Result<Self> {
        Ok(match db.get_setting(KEY)? {
            Some(s) => serde_json::from_str(&s)?,
            None => Self::default(),
        })
    }
    pub fn save(&self, db: &Database) -> Result<()> {
        db.set_setting(KEY, &serde_json::to_string(self)?)
    }
    fn edit(&mut self, id: &str, mut a: Store) -> Result<()> {
        let index = self
            .accounts
            .iter()
            .position(|v| v.id == id)
            .context("未找到存储账户")?;
        let old = &self.accounts[index];
        ensure!(old.kind == a.kind, "请新增账户以切换服务类型");
        let changed = old.endpoint != a.endpoint
            || old.user != a.user
            || old.bucket != a.bucket
            || old.region != a.region;
        if !changed {
            if a.secret.is_empty() {
                a.secret.clone_from(&old.secret);
            }
            if a.token.is_empty() {
                a.token.clone_from(&old.token);
            }
        } else {
            ensure!(
                !a.secret.is_empty() || a.kind == "onedrive",
                "修改服务地址、账户或存储桶后，请重新输入服务凭证"
            );
        }
        a.id = id.to_owned();
        self.validate_account(&a, Some(id))?;
        self.accounts[index] = a;
        Ok(())
    }
    fn validate_account(&self, a: &Store, skip: Option<&str>) -> Result<()> {
        ensure!(
            !a.name.trim().is_empty()
                && a.name.len() <= 128
                && !a.name.chars().any(char::is_control)
                && !self
                    .accounts
                    .iter()
                    .any(|v| Some(v.id.as_str()) != skip && v.name == a.name),
            "名称无效、重复或存储数量已达上限"
        );
        a.validate()
    }
    pub fn add(&mut self, mut a: Store) -> Result<()> {
        ensure!(self.accounts.len() < 32, "存储数量已达上限");
        self.validate_account(&a, None)?;
        a.id = format!("{:032x}", rand::random::<u128>());
        self.accounts.push(a);
        Ok(())
    }
}
impl Store {
    fn validate(&self) -> Result<()> {
        ensure!(!self.user.is_empty(), "请填写账户或客户端 ID");
        match self.kind.as_str() {
            "google" | "onedrive" => ensure!(
                !self.token.is_empty() && (self.kind != "google" || !self.secret.is_empty()),
                "请填写 OAuth 凭证"
            ),
            "webdav" | "s3" | "oss" | "cos" => {
                let url =
                    reqwest::Url::parse(&self.endpoint).map_err(|_| anyhow::anyhow!("地址无效"))?;
                ensure!(
                    url.scheme() == "https"
                        && url.host().is_some()
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.query().is_none()
                        && url.fragment().is_none()
                        && !self.secret.is_empty(),
                    "仅允许不带凭证、查询参数或片段的 HTTPS 地址，密码必填"
                );
                if self.kind != "webdav" {
                    ensure!(
                        !self.bucket.is_empty()
                            && self
                                .bucket
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
                            && !matches!(self.bucket.as_str(), "." | ".."),
                        "桶名称无效"
                    )
                }
                if self.kind == "s3" {
                    ensure!(!self.region.is_empty(), "请填写区域")
                }
            }
            _ => anyhow::bail!("未知存储渠道"),
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Destination {
    pub id: String,
    pub path: String,
    pub keep: usize,
    #[serde(default)]
    plain_cloud: bool,
}
impl Destination {
    fn encrypted(&self, encrypt_local: bool) -> bool {
        if self.id == "local" {
            encrypt_local
        } else {
            !self.plain_cloud
        }
    }
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    #[serde(default)]
    pub before_update: bool,
    modules: Vec<String>,
    targets: Vec<Destination>,
    #[serde(default)]
    zstd: bool,
    level: u32,
    encrypt_local: bool,
}
fn valid_path(p: &str) -> bool {
    p.len() <= 256
        && (p.is_empty()
            || p.split('/').all(|s| {
                !s.is_empty()
                    && s.trim() == s
                    && s.len() <= 96
                    && !s.starts_with('.')
                    && s.chars().all(|c| c.is_alphanumeric() || " -_.".contains(c))
            }))
}
pub fn plan(args: &[String]) -> Result<Plan> {
    ensure!(args.len() == 1 && args[0].len() < 16384, "请配置备份计划");
    let p: Plan = serde_json::from_str(&args[0]).context("备份计划格式错误")?;
    ensure!(
        !p.modules.is_empty()
            && p.modules.len() <= MODULES.len()
            && p.modules.iter().all(|s| MODULES.contains(&s.as_str())),
        "请至少选择一个有效模块"
    );
    ensure!(
        (1..=9).contains(&p.level) && (1..=16).contains(&p.targets.len()),
        "请选择备份目标及压缩等级"
    );
    for (i, t) in p.targets.iter().enumerate() {
        ensure!(
            (t.id == "local" || t.id.len() == 32 && t.id.bytes().all(|c| c.is_ascii_hexdigit()))
                && valid_path(&t.path)
                && (1..=365).contains(&t.keep)
                && !p.targets[..i].iter().any(|x| x.id == t.id),
            "目标重复、保留份数或相对路径无效"
        );
    }
    Ok(p)
}
pub fn validate(db: &Database, args: &[String]) -> Result<()> {
    let p = plan(args)?;
    let stores = Stores::load(db).context("无法读取存储设置")?;
    for t in p.targets {
        if t.id != "local" {
            let a = stores
                .accounts
                .iter()
                .find(|a| a.id == t.id)
                .context("存储账户不存在")?;
            ensure!(
                a.kind != "google" || !t.path.contains('/'),
                "Google Drive 请填写文件夹 ID"
            );
        }
        if t.encrypted(p.encrypt_local) {
            ensure!(
                !stores.passphrase.is_empty()
                    || stores.recipient.parse::<x25519::Recipient>().is_ok(),
                "请先在备份存储中设置备份密码"
            );
        }
    }
    Ok(())
}
#[derive(Serialize, Deserialize, Clone)]
pub struct Record {
    pub name: String,
    pub target: String,
    pub folder: String,
    pub stamp: String,
    pub size: u64,
    pub sha: String,
    pub object: String,
}
fn history_key(id: i64) -> String {
    format!("backup_history_{id}")
}
pub fn history(db: &Database, id: i64) -> Result<Vec<Record>> {
    Ok(match db.get_setting(&history_key(id))? {
        Some(s) => serde_json::from_str(&s)?,
        None => vec![],
    })
}
fn digest(path: &Path) -> Result<String> {
    let mut h = Sha256::new();
    io::copy(&mut File::open(path)?, &mut h)?;
    Ok(hex::encode(h.finalize()))
}
struct Stage(PathBuf);
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn local_copy(src: &Path, dest: &Path) -> Result<()> {
    let mut output = new_file(dest)?;
    if let Err(e) = io::copy(&mut File::open(src)?, &mut output).and_then(|_| output.sync_all()) {
        drop(output);
        let _ = fs::remove_file(dest);
        return Err(e.into());
    }
    Ok(())
}
fn prepared(
    data: &Path,
    plugins: &Path,
    config: &Path,
    p: &Plan,
    key: &str,
    password: &str,
) -> Result<(Stage, String, Option<String>)> {
    let dir = Stage(backup::private_path(
        data,
        &format!(".tmp-{:032x}", rand::random::<u128>()),
    )?);
    backup::scheduled(config, data, plugins, &dir.0, &p.modules, p.level, p.zstd)?;
    let src = dir.0.join("snapshot");
    let hash = digest(&src)?;
    let mut encrypted = None;
    if p.targets.iter().any(|t| t.encrypted(p.encrypt_local)) {
        let out = src.with_extension("enc");
        encrypt(key, password, &src, &out)?;
        encrypted = Some(digest(&out)?);
    }
    Ok((dir, hash, encrypted))
}
pub async fn run(
    task: &DbTask,
    config: &Path,
    cfg: &AppConfig,
    db: &Database,
    attempt: Option<i64>,
) -> Result<String> {
    let _guard = LOCK.lock().await;
    let p = plan(&task.args)?;
    let mut stores = Stores::load(db)?;
    let data = cfg.global.data_dir.clone();
    let mut records = history(db, task.id)?;
    ensure!(
        records.len() <= 6000,
        "该任务的备份记录过多，请检查远端清理权限"
    );
    let cycle_key = format!("backup_cycle_{}", task.id);
    let cycle = if attempt.is_some_and(|n| n > 0) {
        db.get_setting(&cycle_key)?
    } else {
        None
    }
    .unwrap_or_else(|| format!("{:032x}", rand::random::<u128>()));
    if attempt.is_some() {
        db.set_setting(&cycle_key, &cycle)?;
    }
    let prefix = format!("checkin-{}-{cycle}-", task.id);
    let encrypt_local = p.encrypt_local;
    let pending: Vec<_> = p
        .targets
        .iter()
        .filter(|t| {
            !records
                .iter()
                .any(|r| r.name.starts_with(&prefix) && r.target == t.id && r.folder == t.path)
        })
        .cloned()
        .collect();
    if pending.is_empty() {
        return Ok("所有目标已保存，请检查上一轮的清理提示".into());
    }
    // A scheduled retry reuses the encrypted snapshot when all remaining destinations accept it.
    let cached = backup::private_path(&data, "")?.join(format!(".retry-{}.age", task.id));
    let cache_key = format!("backup_retry_{}", task.id);
    let old = db.get_setting(&cache_key)?.unwrap_or_default();
    let cache_tag = format!(
        "v2:{cycle}:{}:{}:{}:{}:",
        stores.recipient, stores.revision, p.zstd, p.level
    );
    let archive_ext = if p.zstd { "tar.zst" } else { "tar.gz" };
    let encrypted_ext = if stores.passphrase.is_empty() {
        "age"
    } else {
        "enc"
    };
    let reuse = attempt.is_some_and(|n| n > 0)
        && pending.iter().all(|t| t.encrypted(encrypt_local))
        && old.starts_with(&cache_tag);
    if attempt == Some(0) && cached.try_exists()? {
        fs::remove_file(&cached)?;
    }
    let config = config.to_owned();
    let plugins = cfg.global.plugins_dir.clone();
    let root = data.clone();
    let key = stores.recipient.clone();
    let password = stores.passphrase.clone();
    let copy = cached.clone();
    let (dir, plain, cipher) = tokio::task::spawn_blocking(move || {
        if reuse && copy.is_file() {
            let dir = Stage(backup::private_path(
                &root,
                &format!(".tmp-{:032x}", rand::random::<u128>()),
            )?);
            let out = dir.0.join("snapshot.enc");
            let mut src = backup::secure_open(&copy)?;
            io::copy(&mut src, &mut new_file(&out)?)?;
            let sha = digest(&out)?;
            ensure!(old.ends_with(&sha), "重试缓存校验失败");
            return Ok((dir, String::new(), Some(sha)));
        }
        prepared(&root, &plugins, &config, &p, &key, &password)
    })
    .await?
    .context("创建备份失败，请检查备份加密设置、目录权限和磁盘空间")?;
    let mut messages = vec![];
    let mut failed = false;
    for t in pending {
        let local = t.id == "local";
        let alias = stores
            .accounts
            .iter()
            .find(|a| a.id == t.id)
            .map(|a| a.name.clone())
            .unwrap_or_else(|| {
                if local {
                    "本地".into()
                } else {
                    "已移除的渠道".into()
                }
            });
        let encrypted = t.encrypted(encrypt_local);
        let ext = if encrypted {
            format!("{archive_ext}.{encrypted_ext}")
        } else {
            archive_ext.to_owned()
        };
        let src = dir.0.join(if encrypted {
            "snapshot.enc"
        } else {
            "snapshot"
        });
        let name = format!("{prefix}{:016x}.{ext}", rand::random::<u64>());
        let mut r = Record {
            name: name.clone(),
            target: t.id.clone(),
            folder: t.path.clone(),
            stamp: chrono::Utc::now().to_rfc3339(),
            size: fs::metadata(&src)?.len(),
            sha: if encrypted {
                cipher.clone().context("加密失败")?
            } else {
                plain.clone()
            },
            object: String::new(),
        };
        let mut session = None;
        let result: Result<()> = async {
            if local {
                let dest = backup::private_path(&data, &t.path)?.join(&name);
                let sha = r.sha.clone();
                tokio::task::spawn_blocking(move || {
                    local_copy(&src, &dest)?;
                    ensure!(digest(&dest)? == sha, "校验失败");
                    Ok::<_, anyhow::Error>(())
                })
                .await??;
            } else {
                let client = remote::Session::open(db, &mut stores, &t).await?;
                r.object = client.upload(&r, &src).await?;
                session = Some(client);
            }
            Ok(())
        }
        .await;
        if let Err(e) = result {
            failed = true;
            let reason = e
                .downcast_ref::<reqwest::Error>()
                .map(|e| {
                    if e.is_timeout() {
                        "网络超时"
                    } else {
                        "连接失败"
                    }
                })
                .unwrap_or("请检查权限、路径、空间及校验结果");
            let reason = remote::diagnostic(&e).unwrap_or(reason);
            messages.push(format!("{alias}：失败，{reason}"));
            continue;
        }
        records.insert(0, r);
        db.set_setting(&history_key(task.id), &serde_json::to_string(&records)?)?;
        let old: Vec<_> = records
            .iter()
            .filter(|r| r.target == t.id && r.folder == t.path)
            .skip(t.keep)
            .cloned()
            .collect();
        let mut clean = true;
        let mut detail = String::new();
        for entry in old {
            if !entry.name.starts_with(&format!("checkin-{}-", task.id))
                || entry.name.contains(['/', '\\'])
            {
                clean = false;
                continue;
            }
            let removed = if let Some(c) = &session {
                match c.remove(&entry).await {
                    Ok(()) => true,
                    Err(e) => {
                        if detail.is_empty() {
                            if let Some(reason) = remote::diagnostic(&e) {
                                detail = format!("，{reason}");
                            }
                        }
                        false
                    }
                }
            } else {
                let path = backup::private_path(&data, &t.path)?.join(&entry.name);
                tokio::task::spawn_blocking(move || match fs::symlink_metadata(&path) {
                    Ok(m) if m.is_file() && digest(&path).ok().as_ref() == Some(&entry.sha) => {
                        fs::remove_file(path).is_ok()
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => true,
                    _ => false,
                })
                .await?
            };
            if removed {
                records.retain(|r| r.name != entry.name)
            } else {
                clean = false
            }
        }
        db.set_setting(&history_key(task.id), &serde_json::to_string(&records)?)?;
        messages.push(format!(
            "{alias}：{}{detail}",
            if clean {
                "成功"
            } else {
                "已保存，旧备份清理失败"
            }
        ));
    }
    if let Some(n) = attempt {
        if failed && n < task.max_retries && cipher.is_some() && !reuse {
            let encrypted = dir.0.join("snapshot.enc");
            if cached.try_exists()? {
                fs::remove_file(&cached)?;
            }
            fs::rename(encrypted, &cached)?;
            db.set_setting(&cache_key, &format!("{cache_tag}{}", cipher.unwrap()))?;
        } else if (!failed || n >= task.max_retries) && cached.try_exists()? {
            fs::remove_file(&cached)?;
        }
    }
    if messages.is_empty() {
        messages.push("没有待处理的目标".into());
    }
    let msg = messages.join("；");
    ensure!(!failed, "{msg}");
    Ok(msg)
}

pub fn overview(db: &Database) -> Result<serde_json::Value> {
    let stores = Stores::load(db)?;
    let accounts: Vec<_> = stores
        .accounts
        .iter()
        .map(|s| serde_json::json!({"name":s.name,"kind":s.kind,"id":s.id,"endpoint":s.endpoint,"user":s.user,"bucket":s.bucket,"region":s.region}))
        .collect();
    let mut rows = vec![];
    for task in db
        .list_tasks()?
        .into_iter()
        .filter(|t| t.task_type == "backup")
    {
        for r in history(db, task.id)?.into_iter().take(100) {
            rows.push((r.stamp.clone(),serde_json::json!({"task":task.name,"record":{"name":r.name,"folder":r.folder,"stamp":r.stamp,"target":r.target,"size":r.size,"sha":r.sha}})));
            if rows.len() > 200 {
                rows.sort_unstable_by(|a, b| b.0.cmp(&a.0));
                rows.truncate(100);
            }
        }
    }
    rows.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    rows.truncate(100);
    Ok(
        serde_json::json!({"accounts":accounts,"recipient":stores.recipient,"password_set":!stores.passphrase.is_empty(),"history":rows.into_iter().map(|e|e.1).collect::<Vec<_>>() }),
    )
}
pub async fn change(
    db: &Database,
    action: &str,
    id: &str,
    account: Store,
    recipient: String,
    passphrase: String,
) -> Result<()> {
    let mut stores = Stores::load(db).context("无法读取存储")?;
    match action {
        "passphrase" | "init_passphrase" => {
            ensure!(
                action != "init_passphrase"
                    || (stores.passphrase.is_empty() && stores.recipient.is_empty()),
                "已有备份加密设置，请重新打开任务确认"
            );
            ensure!(
                passphrase.trim().chars().count() >= 12
                    && passphrase.len() <= 512
                    && !passphrase.chars().any(char::is_control),
                "备份密码至少 12 个字符，最多 512 字节，不可包含控制字符"
            );
            stores.passphrase = passphrase;
            stores.recipient.clear();
            stores.revision = format!("{:032x}", rand::random::<u128>());
        }
        "key" => {
            ensure!(stores.passphrase.is_empty(), "已切换到密码加密，请刷新面板");
            ensure!(
                recipient.parse::<x25519::Recipient>().is_ok(),
                "请输入 age1 开头的公钥"
            );
            stores.recipient = recipient;
        }
        "add" => stores.add(account)?,
        "edit" => stores.edit(id, account)?,
        "delete" => {
            ensure!(
                !db.list_tasks()?
                    .iter()
                    .filter(|t| t.task_type == "backup")
                    .any(|t| plan(&t.args).is_ok_and(|p| p.targets.iter().any(|s| s.id == id))),
                "请先解除任务对此账户的引用"
            );
            stores.accounts.retain(|a| a.id != id);
        }
        "test" => {
            let target = Destination {
                id: id.to_owned(),
                path: String::new(),
                keep: 1,
                plain_cloud: false,
            };
            let test = async {
                remote::Session::open(db, &mut stores, &target)
                    .await?
                    .test()
                    .await
            };
            return tokio::time::timeout(std::time::Duration::from_secs(40), test)
                .await
                .context("连接超时")?
                .map_err(|e| {
                    anyhow::anyhow!(
                        "{}",
                        remote::diagnostic(&e)
                            .unwrap_or("连接失败，请检查授权、访问地址及目录读取权限")
                    )
                });
        }
        _ => anyhow::bail!("无效操作"),
    }
    stores.save(db).context("无法保存备份设置")
}

/// Extract into a new private directory only. Never open an externally supplied
/// database for writing, and never let tar materialise links or device nodes.
pub fn restore(
    input: &Path,
    output: &Path,
    key: Option<&Path>,
    expected: Option<&str>,
) -> Result<()> {
    use std::io::Read;
    if let Some(hash) = expected {
        ensure!(digest(input)?.eq_ignore_ascii_case(hash), "归档摘要不匹配")
    }
    let mut file = io::BufReader::new(File::open(input)?);
    use std::io::BufRead;
    let encrypted = file.fill_buf()?.starts_with(b"age-encryption.org/");
    let read_password = || -> Result<String> {
        use std::io::IsTerminal;
        let password = if io::stdin().is_terminal() {
            rpassword::prompt_password("请输入创建此备份时的备份密码：")?
        } else {
            let mut line = String::new();
            io::stdin().lock().take(515).read_line(&mut line)?;
            line.trim_end_matches(['\r', '\n']).to_owned()
        };
        ensure!(
            !password.is_empty() && password.len() <= 512,
            "请提供备份密码"
        );
        Ok(password)
    };
    let reader: Box<dyn Read> = if file.fill_buf()?.starts_with(password::MAGIC) {
        ensure!(key.is_none(), "密码备份无需 --key");
        Box::new(password::Reader::open(file, &read_password()?)?)
    } else if encrypted {
        let dec = age::Decryptor::new_buffered(file)?;
        if dec.is_scrypt() {
            ensure!(key.is_none(), "密码备份无需 --key，请直接运行恢复命令");
            let password = read_password()?;
            let mut id = age::scrypt::Identity::new(password.into());
            id.set_max_work_factor(16);
            Box::new(
                dec.decrypt(std::iter::once(&id as &dyn age::Identity))
                    .context("备份密码错误或文件损坏")?,
            )
        } else {
            let k = key.context("旧版加密备份需要 --key recovery.key")?;
            let id = fs::read_to_string(k)?
                .trim()
                .parse::<x25519::Identity>()
                .map_err(|_| anyhow::anyhow!("私钥无效"))?;
            Box::new(dec.decrypt(std::iter::once(&id as &dyn age::Identity))?)
        }
    } else {
        ensure!(key.is_none(), "此文件不是 age 加密备份");
        Box::new(file)
    };
    let mut dir = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        dir.mode(0o700);
    }
    dir.create(output).context("恢复目录必须不存在")?;
    let result = (|| -> Result<()> {
        let mut reader = io::BufReader::new(reader);
        let decoded: Box<dyn Read> = if reader.fill_buf()?.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
            let mut decoder = zstd::Decoder::with_buffer(reader)?;
            decoder.window_log_max(20)?;
            Box::new(decoder)
        } else {
            Box::new(flate2::read::MultiGzDecoder::new(reader))
        };
        let mut archive = tar::Archive::new(decoded);
        let mut total = 0u64;
        for item in archive.entries()? {
            let mut entry = item?;
            let p = entry.path()?.into_owned();
            ensure!(
                p.components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
                    && (p.starts_with("plugins")
                        || [
                            "data",
                            "manifest.json",
                            "config.toml",
                            "data/checkin.db",
                            "data/secrets.key"
                        ]
                        .iter()
                        .any(|s| p == Path::new(s))),
                "归档路径不受支持"
            );
            let path = output.join(&p);
            if entry.header().entry_type().is_dir() {
                ensure!(
                    p.starts_with("plugins") || p == Path::new("data"),
                    "无效目录"
                );
                dir.create(&path)?;
            } else {
                ensure!(entry.header().entry_type().is_file(), "拒绝链接或特殊文件");
                total = total.checked_add(entry.size()).context("归档过大")?;
                ensure!(total <= 16 * 1024 * 1024 * 1024, "展开大小超过 16 GiB");
                let mut dest = new_file(&path)?;
                let bytes = io::copy(&mut entry, &mut dest)?;
                ensure!(bytes == entry.size(), "文件不完整");
                dest.sync_all()?;
            }
        }
        io::copy(&mut archive.into_inner(), &mut io::sink())?;
        let meta: serde_json::Value =
            serde_json::from_reader(File::open(output.join("manifest.json"))?.take(65536))?;
        let modules = meta["modules"].as_array().context("无模块清单")?;
        ensure!(!modules.is_empty(), "空备份");
        for m in modules {
            let module = m.as_str().context("错误的模块")?;
            ensure!(MODULES.contains(&module), "未知模块");
            match module {
                "plugins" => ensure!(output.join("plugins").is_dir(), "缺少插件目录"),
                "config" => ensure!(output.join("config.toml").is_file(), "缺少配置"),
                _ => ensure!(output.join("data/checkin.db").is_file(), "缺少数据库"),
            }
        }
        if output.join("data/checkin.db").exists() {
            let db = rusqlite::Connection::open_with_flags(
                output.join("data/checkin.db"),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )?;
            db.execute_batch("PRAGMA trusted_schema=OFF;PRAGMA cache_size=-256")?;
            ensure!(
                db.query_row("PRAGMA quick_check", [], |row| row.get::<_, String>(0))? == "ok",
                "数据库损坏"
            );
            crate::vault::verify_backup(&db, &output.join("data"))?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(output);
    }
    result
}

pub async fn download(db: &Database, data: &Path, id: &str) -> Result<File> {
    ensure!(
        !id.contains(['/', '\\']) && id.starts_with("checkin-"),
        "归档名称无效"
    );
    for task in db.list_tasks()?.iter().filter(|t| t.task_type == "backup") {
        if let Some(r) = history(db, task.id)?.into_iter().find(|e| e.name == id) {
            if r.target == "local" {
                let path = backup::private_path(data, &r.folder)?.join(id);
                return tokio::task::spawn_blocking(move || {
                    use std::io::Seek;
                    let mut f = backup::secure_open(&path)?;
                    let mut hash = Sha256::new();
                    io::copy(&mut f, &mut hash)?;
                    ensure!(hex::encode(hash.finalize()) == r.sha, "校验失败");
                    f.rewind()?;
                    Ok(f)
                })
                .await?;
            }
            let mut stores = Stores::load(db)?;
            let t = Destination {
                id: r.target.clone(),
                path: r.folder.clone(),
                keep: 1,
                plain_cloud: false,
            };
            let stage = Stage(backup::private_path(
                data,
                &format!(".tmp-{:032x}", rand::random::<u128>()),
            )?);
            let path = stage.0.join(id);
            remote::Session::open(db, &mut stores, &t)
                .await?
                .retrieve(&r, &path)
                .await?;
            return Ok(File::open(path)?);
        }
    }
    anyhow::bail!("无备份记录")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn edit_keeps_binding_and_scopes_credentials() -> Result<()> {
        let mut stores = Stores::default();
        stores.add(Store {
            kind: "webdav".into(),
            name: "original".into(),
            user: "example".into(),
            endpoint: "https://example.org/dav/".into(),
            secret: "fixture".into(),
            ..Default::default()
        })?;
        let mut edit = stores.accounts[0].clone();
        let id = edit.id.clone();
        edit.name = "renamed".into();
        edit.secret.clear();
        stores.edit(&id, edit.clone())?;
        assert_eq!(stores.accounts[0].secret, "fixture");
        edit.endpoint = "https://example.net/dav/".into();
        assert!(stores.edit(&id, edit.clone()).is_err());
        edit.secret = "new".into();
        stores.edit(&id, edit)?;
        assert_eq!(stores.accounts[0].id, id);
        assert_eq!(stores.accounts[0].secret, "new");
        Ok(())
    }
    #[test]
    fn cloud_backup_defaults_to_encrypted_per_destination() {
        let mut target: Destination =
            serde_json::from_str(r#"{"id":"cloud","path":"","keep":7}"#).unwrap();
        assert!(target.encrypted(false));
        target.plain_cloud = true;
        assert!(!target.encrypted(true));
        target.id = "local".into();
        assert!(target.encrypted(true));
        assert!(!target.encrypted(false));
    }

    #[test]
    fn rejects_unsafe_paths_and_non_https() {
        for p in [
            "../a", "/etc", "a//b", "a/..", "x\\y", "x?y", "...", "%2e%2e",
        ] {
            assert!(!valid_path(p))
        }
        assert!(valid_path("路由器/每日备份"));
        for endpoint in [
            "http://example.org",
            "https://name:pass@example.org",
            "https://example.org/?key=test",
        ] {
            assert!(Store {
                endpoint: endpoint.into(),
                user: "foo".into(),
                secret: "test".into(),
                kind: "webdav".into(),
                ..Default::default()
            }
            .validate()
            .is_err());
        }
    }
    #[test]
    fn wrong_key_and_truncated_backup_leave_no_output() -> Result<()> {
        let dir = Stage(
            std::env::temp_dir().join(format!("checkin-test-{:032x}", rand::random::<u128>())),
        );
        fs::create_dir(&dir.0)?;
        let key = dir.0.join("key");
        let other = dir.0.join("other");
        let recipient = keygen(&key)?;
        keygen(&other)?;
        assert!(keygen(&key).is_err());
        let input = dir.0.join("in");
        let encrypted = dir.0.join("out");
        let restored = dir.0.join("restore");
        fs::write(&input, b"fixture")?;
        encrypt(&recipient, "", &input, &encrypted)?;
        assert!(decrypt(&other, &encrypted, &restored).is_err());
        assert!(!restored.exists());
        let len = fs::metadata(&encrypted)?.len();
        OpenOptions::new()
            .write(true)
            .open(&encrypted)?
            .set_len(len - 1)?;
        assert!(decrypt(&key, &encrypted, &restored).is_err());
        assert!(!restored.exists());
        Ok(())
    }
}
