use anyhow::{anyhow, Context, Result};
use reqwest::{Client, Url};
use std::path::{Path, PathBuf};

/// Only ordinary files and real directories inside the configured plugin tree.
/// The tree itself must be owned by the service and its trusted operator.
pub fn script_path(root: &Path, relative: &str) -> Result<PathBuf> {
    anyhow::ensure!(relative.ends_with(".js"), "只允许 JavaScript 文件");
    let mut path = root.to_path_buf();
    let mut names = relative.split('/').peekable();
    while let Some(name) = names.next() {
        anyhow::ensure!(
            !name.is_empty()
                && !name.starts_with('.')
                && !name.ends_with(['.', ' '])
                && !name.contains(['\\', ':'])
                && !name.chars().any(char::is_control)
                && matches!(
                    Path::new(name).components().next(),
                    Some(std::path::Component::Normal(_))
                ),
            "无效的脚本路径"
        );
        path.push(name);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) => {
                let valid = if names.peek().is_some() {
                    meta.is_dir()
                } else {
                    meta.is_file()
                };
                anyhow::ensure!(valid && !meta.is_symlink(), "脚本路径不允许链接或特殊文件");
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(path)
}

pub fn write_script(root: &Path, relative: &str, content: &str) -> Result<PathBuf> {
    use std::io::Write;
    let dest = script_path(root, relative)?;
    let parent = dest.parent().context("脚本缺少父目录")?;
    std::fs::create_dir_all(parent)?;
    let tmp = parent.join(format!(".checkin-{:032x}.tmp", rand::random::<u128>()));
    let mut file = std::fs::File::create_new(&tmp)?;
    let result = file.write_all(content.as_bytes());
    drop(file);
    if let Err(e) = result.and_then(|_| std::fs::rename(&tmp, &dest)) {
        let _ = std::fs::remove_file(tmp);
        return Err(e.into());
    }
    Ok(dest)
}

#[derive(Debug, Clone)]
pub struct PluginMeta {
    pub name: String,
    pub title: String,
    pub cron: Option<String>,
    pub fields: Vec<String>,
    pub url: Option<String>,
    pub guide: Option<String>,
    pub snippet: Option<String>,
    pub path: PathBuf,
}

/// Recursively scan `plugins_dir` (and its repo subfolders) for runnable `*.js` plugins.
pub fn list_plugins(plugins_dir: &Path) -> Result<Vec<PluginMeta>> {
    let mut plugins = Vec::new();
    if !plugins_dir.exists() {
        return Ok(plugins);
    }
    collect_plugins(plugins_dir, plugins_dir, &mut plugins)?;
    plugins.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(plugins)
}

fn collect_plugins(root: &Path, dir: &Path, out: &mut Vec<PluginMeta>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_symlink() {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            collect_plugins(root, &path, out)?;
        } else if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("js") {
            let content = std::fs::read_to_string(&path).unwrap_or_default();
            if !content.contains("function run") {
                continue;
            }
            let rel = path.strip_prefix(root).unwrap_or(&path);
            let rel_name = rel.with_extension("").to_string_lossy().replace('\\', "/");
            let mut meta = parse_source(&path, rel_name.clone(), &content);
            meta.name = rel_name;
            out.push(meta);
        }
    }
    Ok(())
}

fn normalize_plugin_url(value: &str) -> Option<String> {
    if value.contains('\\') || value.chars().any(char::is_control) {
        return None;
    }
    let (scheme, rest) = value.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let url = Url::parse(value).ok()?;
    if !url.has_host() || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    Some(url.into())
}

/// Parse `@name`, `@title`, `@cron`, `@fields`, `@url`, `@guide`, `@snippet` from header comments of a JS plugin.
pub fn parse_meta(path: &Path, fallback_name: String) -> PluginMeta {
    let content = std::fs::read_to_string(path).unwrap_or_default();
    parse_source(path, fallback_name, &content)
}

pub fn parse_source(path: &Path, fallback_name: String, content: &str) -> PluginMeta {
    let mut name = fallback_name.clone();
    let mut title = fallback_name;
    let mut cron = None;
    let mut fields = Vec::new();
    let mut url = None;
    let mut guide = None;
    let mut snippet = None;

    for line in content.lines().take(35) {
        let header = line
            .trim_start()
            .trim_start_matches("//")
            .trim_start_matches('*')
            .trim_start();
        let trimmed = header.trim_end();
        if let Some(rest) = trimmed.strip_prefix("@name") {
            let v = rest.trim();
            if !v.is_empty() {
                name = v.to_string();
            }
        } else if let Some(rest) = trimmed.strip_prefix("@title") {
            let v = rest.trim();
            if !v.is_empty() {
                title = v.to_string();
            }
        } else if let Some(rest) = trimmed.strip_prefix("@cron") {
            let v = rest.trim();
            if !v.is_empty() {
                cron = Some(v.to_string());
            }
        } else if let Some(rest) = trimmed.strip_prefix("@fields") {
            fields = rest
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
        } else if let Some(rest) = header.strip_prefix("@url") {
            url = normalize_plugin_url(rest.trim_matches(' '));
        } else if let Some(rest) = trimmed.strip_prefix("@guide") {
            let v = rest.trim();
            if !v.is_empty() {
                guide = Some(v.to_string());
            }
        } else if let Some(rest) = trimmed.strip_prefix("@snippet") {
            let v = rest.trim();
            if !v.is_empty() {
                snippet = Some(v.to_string());
            }
        }
    }

    PluginMeta {
        name,
        title,
        cron,
        fields,
        url,
        guide,
        snippet,
        path: path.to_path_buf(),
    }
}

/// Download a single JavaScript plugin and return its relative filename and source.
pub async fn fetch_plugin(url: &str, custom_name: Option<&str>) -> Result<(String, String)> {
    let client = Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let mut resp = client
        .get(url)
        .send()
        .await
        .with_context(|| format!("failed to download plugin from {url}"))?;
    if !resp.status().is_success() {
        return Err(anyhow!("download failed with HTTP {}", resp.status()));
    }
    const MAX_PLUGIN_BYTES: usize = 1024 * 1024;
    let mut bytes = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        anyhow::ensure!(
            chunk.len() <= MAX_PLUGIN_BYTES - bytes.len(),
            "插件文件超过 1 MiB"
        );
        bytes.extend_from_slice(&chunk);
    }
    let body = String::from_utf8(bytes).context("插件文件必须为 UTF-8")?;

    let filename = if let Some(name) = custom_name {
        if name.ends_with(".js") {
            name.to_string()
        } else {
            format!("{name}.js")
        }
    } else {
        url.split('/')
            .last()
            .and_then(|s| s.split('?').next())
            .filter(|s| s.ends_with(".js"))
            .map(|s| s.to_string())
            .ok_or_else(|| anyhow!("could not infer .js filename from URL; pass --name <name>"))?
    };

    Ok((filename, body))
}

#[test]
fn script_tree_accepts_only_regular_js_entries() {
    let root = std::env::temp_dir().join(format!("checkin-scripts-{}", rand::random::<u64>()));
    std::fs::create_dir(&root).unwrap();
    let path = write_script(&root, "sample/demo.js", "export function run() {}").unwrap();
    assert_eq!(path, root.join("sample").join("demo.js"));
    assert_eq!(list_plugins(&root).unwrap().len(), 1);
    for invalid in ["/demo.js", "../demo.js", "sample/../demo.js", "demo.txt", ".hidden.js"] {
        assert!(script_path(&root, invalid).is_err());
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.join("sample"), root.join("alias")).unwrap();
        assert!(script_path(&root, "alias/demo.js").is_err());
        assert_eq!(list_plugins(&root).unwrap().len(), 1);
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(test)]
mod plugin_url_tests {
    use super::*;

    #[test]
    fn normalizes_absolute_http_plugin_urls() {
        for (value, expected) in [
            ("HTTP://EXAMPLE.COM:80", "http://example.com/"),
            (
                "https://Example.com:443/a/../guide?key=value#help",
                "https://example.com/guide?key=value#help",
            ),
        ] {
            let source = format!("// @url {value}");
            let meta = parse_source(Path::new("plugin.js"), "plugin".into(), &source);
            assert_eq!(meta.url.as_deref(), Some(expected));
        }
    }

    #[test]
    fn discards_invalid_plugin_urls() {
        for value in [
            "javascript:alert(1)",
            "data:text/html,hello",
            "//example.com",
            "/guide",
            "https:example.com",
            "https:///example.com",
            "https://",
            "https://example.com:65536",
            "https://user:password@example.com",
            "https://@example.com",
            "https://example.com\\guide",
            "https://exam\tple.com",
            "https://example.com\t",
            "https://example.com/\u{85}",
        ] {
            let source = format!("// @url {value}");
            let meta = parse_source(Path::new("plugin.js"), "plugin".into(), &source);
            assert_eq!(meta.url, None, "{value:?}");
        }
    }
}
