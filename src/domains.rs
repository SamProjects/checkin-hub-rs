use anyhow::{ensure, Context, Result};
use reqwest::Url;

pub fn parse(source: &str) -> Result<Vec<String>> {
    let mut declaration = None;
    let mut header = true;
    for line in source.lines() {
        let trimmed = line.trim_start();
        if let Some(comment) = trimmed.strip_prefix("//") {
            if comment.trim_start().starts_with("@domains") {
                ensure!(header, "@domains 必须位于脚本头部");
                let value = line
                    .trim_start_matches(' ')
                    .strip_prefix("// @domains ")
                    .context("无效的 @domains 声明格式")?;
                ensure!(declaration.replace(value).is_none(), "重复的 @domains 声明");
            }
        } else if !trimmed.is_empty() {
            header = false;
        }
    }

    let declaration = declaration.context("缺少 @domains 声明")?.trim_matches(' ');
    if declaration == "none" {
        return Ok(Vec::new());
    }

    let mut domains = Vec::new();
    for item in declaration.split(',') {
        ensure!(domains.len() < 64, "@domains 最多允许 64 个域名");
        let entry = item.trim_matches(' ').to_ascii_lowercase();
        let wildcard = entry.strip_prefix("*.");
        let host = wildcard.unwrap_or(&entry);
        ensure!(valid_host(host), "无效的 @domains 域名：{item:?}");
        if wildcard.is_some() {
            ensure!(
                psl::domain_str(host).is_some(),
                "通配符域名范围过大：{item:?}"
            );
        }
        ensure!(!domains.contains(&entry), "重复的 @domains 域名：{item:?}");
        domains.push(entry);
    }
    Ok(domains)
}

fn valid_host(host: &str) -> bool {
    let Some((_, suffix)) = host.rsplit_once('.') else {
        return false;
    };
    if host.len() > 253
        || !suffix.bytes().any(|byte| byte.is_ascii_alphabetic())
        || matches!(
            suffix,
            "localhost" | "local" | "internal" | "invalid" | "test" | "onion" | "alt"
        )
        || host == "home.arpa"
        || host.ends_with(".home.arpa")
    {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    })
}

pub fn allows(domains: &[String], url: &Url) -> bool {
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return false;
    }
    let Some(host) = url.domain().filter(|host| valid_host(host)) else {
        return false;
    };

    domains.iter().any(|domain| {
        if let Some(suffix) = domain.strip_prefix("*.") {
            host.strip_suffix(suffix)
                .is_some_and(|prefix| prefix.ends_with('.') && prefix.len() > 1)
        } else {
            host == domain
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_one_declaration_from_the_header() {
        assert!(parse("// @domains none\nexport function run() {}")
            .unwrap()
            .is_empty());
        assert_eq!(
            parse("// @name plugin\r\n// @domains Example.com, *.smzdm.com\r\n").unwrap(),
            ["example.com", "*.smzdm.com"]
        );
        for source in [
            "",
            "export function run() {}\n// @domains example.com",
            "// @domains none\n// @domains example.com",
            "// @domains example.com\nexport function run() {}\n// @domains none",
            "// @domains",
            "// @domains *",
            "// @domains *.com",
            "// @domains *.co.uk",
            "// @domains *.github.io",
            "// @domains 127.0.0.1",
            "// @domains 0x7f.0.0.1",
            "// @domains [::1]",
            "// @domains app.local",
            "// @domains router.home.arpa",
            "// @domains none,example.com",
            "// @domains example.com,",
            "// @domains example.com,EXAMPLE.COM",
            "// @domains\texample.com",
            "// @domains example.com,\u{a0}smzdm.com",
            "// @domains exam ple.com",
        ] {
            assert!(parse(source).is_err(), "{source:?}");
        }
    }

    #[test]
    fn caps_the_number_of_domains() {
        let entries: Vec<_> = (0..65).map(|i| format!("site{i}.example.com")).collect();
        assert_eq!(
            parse(&format!("// @domains {}", entries[..64].join(",")))
                .unwrap()
                .len(),
            64
        );
        assert!(parse(&format!("// @domains {}", entries.join(","))).is_err());
    }

    #[test]
    fn matches_only_authorized_http_hosts() {
        let domains = parse("// @domains example.com, *.smzdm.com").unwrap();
        for url in [
            "https://EXAMPLE.COM/",
            "http://a.smzdm.com/",
            "https://a.b.smzdm.com:8443/",
        ] {
            assert!(allows(&domains, &Url::parse(url).unwrap()), "{url}");
        }
        for url in [
            "https://www.example.com/",
            "https://smzdm.com/",
            "https://a-smzdm.com/",
            "https://a.smzdm.com.evil.com/",
            "https://example.com./",
            "https://user@example.com/",
            "ftp://example.com/",
            "http://127.0.0.1/",
        ] {
            assert!(!allows(&domains, &Url::parse(url).unwrap()), "{url}");
        }
    }
}
