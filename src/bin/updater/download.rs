use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::{redirect, Client, Response};
use ring::signature::{UnparsedPublicKey, ED25519};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::AsyncWriteExt;

const RELEASES: &str = "https://api.github.com/repos/SamProjects/checkin-hub-rs/releases/latest";
const DOWNLOADS: &str = "https://github.com/SamProjects/checkin-hub-rs/releases/download";
const MAX_ARCHIVE: u64 = 64 * 1024 * 1024;
const MAX_EXPANDED: u64 = 128 * 1024 * 1024;

pub fn public_key() -> Result<String> {
    let text = option_env!("CHECKIN_RELEASE_PUBLIC_KEY").context("No embedded release key")?;
    decode_usign::<42>(text)?;
    Ok(text.to_owned())
}

fn decode_usign<const N: usize>(text: &str) -> Result<[u8; N]> {
    let mut lines = text.split_terminator('\n');
    let comment = lines
        .next()
        .and_then(|line| line.strip_prefix("untrusted comment: "))
        .context("Invalid usign comment")?;
    ensure!(
        !comment.is_empty() && !comment.chars().any(char::is_control),
        "Invalid usign comment"
    );
    let body = lines.next().context("Missing usign payload")?;
    ensure!(lines.next().is_none(), "Unexpected usign text");
    let data: [u8; N] = STANDARD
        .decode(body)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("Invalid usign payload length"))?;
    ensure!(data.starts_with(b"Ed"), "Unsupported usign algorithm");
    Ok(data)
}

fn verify_manifest(public: &str, signature: &str, manifest: &[u8]) -> Result<()> {
    let key = decode_usign::<42>(public)?;
    let signature = decode_usign::<74>(signature)?;
    ensure!(
        key[..10] == signature[..10],
        "Release signature uses a different key"
    );
    UnparsedPublicKey::new(&ED25519, &key[10..])
        .verify(manifest, &signature[10..])
        .map_err(|_| anyhow::anyhow!("Invalid release signature"))
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    digest: Option<String>,
}

impl Release {
    fn asset(&self, name: &str) -> Result<&Asset> {
        let mut assets = self.assets.iter().filter(|asset| asset.name == name);
        let asset = assets
            .next()
            .with_context(|| format!("Missing asset {name}"))?;
        ensure!(assets.next().is_none(), "Duplicate asset {name}");
        Ok(asset)
    }
}

fn version(text: &str) -> Option<[u64; 3]> {
    let mut parts = text.split('.');
    let mut number = || {
        let part = parts.next()?;
        if (part.len() > 1 && part.starts_with('0'))
            || !part.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        part.parse::<u64>().ok()
    };
    let parsed = [number()?, number()?, number()?];
    parts.next().is_none().then_some(parsed)
}

fn client() -> Result<Client> {
    Ok(Client::builder()
        .use_rustls_tls()
        .no_proxy()
        .https_only(true)
        .no_gzip()
        .user_agent("checkin-hub-rs-updater")
        .connect_timeout(Duration::from_secs(10))
        .redirect(redirect::Policy::custom(|attempt| {
            let url = attempt.url();
            if attempt.previous().len() > 3
                || url.scheme() != "https"
                || !url.username().is_empty()
                || url.password().is_some()
                || url.port_or_known_default() != Some(443)
                || !matches!(
                    url.host_str(),
                    Some(
                        "github.com"
                            | "release-assets.githubusercontent.com"
                            | "objects.githubusercontent.com"
                    )
                )
            {
                attempt.error("Untrusted GitHub download redirect")
            } else {
                attempt.follow()
            }
        }))
        .build()?)
}

async fn response(client: &Client, url: &str, seconds: u64) -> Result<Response> {
    Ok(client
        .get(url)
        .timeout(Duration::from_secs(seconds))
        .header(reqwest::header::CACHE_CONTROL, "no-cache")
        .send()
        .await?
        .error_for_status()?)
}

async fn limited_bytes(mut response: Response, limit: usize) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            chunk.len() <= limit - data.len(),
            "Release response exceeds its size limit"
        );
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}

struct TempFile(PathBuf);

impl TempFile {
    fn prepare(destination: &Path, suffix: &str) -> Result<Self> {
        let basename = destination
            .file_name()
            .context("Missing destination filename")?;
        let mut name = OsString::from(".");
        name.push(basename);
        name.push(suffix);
        let path = destination.with_file_name(name);
        match fs::remove_file(&path) {
            Ok(()) => (),
            Err(err) if err.kind() == io::ErrorKind::NotFound => (),
            Err(err) => return Err(err.into()),
        }
        Ok(Self(path))
    }

    fn create(&self, mode: u32) -> Result<File> {
        Ok(OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&self.0)?)
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

async fn archive_digest(mut response: Response, file: File) -> Result<String> {
    let mut file = tokio::fs::File::from_std(file);
    let mut bytes = 0;
    let mut sha = Sha256::new();
    while let Some(chunk) = response.chunk().await? {
        bytes += chunk.len() as u64;
        ensure!(
            bytes <= MAX_ARCHIVE,
            "Release archive exceeds its size limit"
        );
        sha.update(&chunk);
        file.write_all(&chunk).await?;
    }
    file.flush().await?;
    ensure!(bytes != 0, "Empty release archive");
    Ok(hex::encode(sha.finalize()))
}

fn extract_program(archive: impl Read, mut program: impl io::Write) -> Result<()> {
    let gzip = flate2::read::GzDecoder::new(archive);
    let mut tar = tar::Archive::new(gzip.take(MAX_EXPANDED + 1));
    let mut found = false;
    for entry in tar.entries()? {
        let mut entry = entry?;
        if !matches!(
            entry.path_bytes().as_ref(),
            b"./checkin-hub-rs" | b"checkin-hub-rs"
        ) {
            continue;
        }
        ensure!(
            !found && entry.header().entry_type().is_file(),
            "Invalid or duplicate release executable"
        );
        ensure!(
            (1..=MAX_ARCHIVE).contains(&entry.size()),
            "Invalid release executable size"
        );
        ensure!(
            io::copy(&mut entry, &mut program)? == entry.size(),
            "Incomplete release executable"
        );
        found = true;
    }
    let mut data = tar.into_inner();
    io::copy(&mut data, &mut io::sink())?;
    ensure!(
        data.limit() > 0,
        "Expanded release archive exceeds its size limit"
    );
    ensure!(found, "Release executable is missing");
    Ok(())
}

/// The caller must serialize fetches and own the protected destination directory.
pub async fn fetch(current: &str, destination: &Path) -> Result<Option<String>> {
    let current = version(current).context("Invalid installed version")?;
    let archive = TempFile::prepare(destination, ".download")?;
    let program = TempFile::prepare(destination, ".extract")?;
    let client = client()?;
    let release: Release = serde_json::from_slice(
        &limited_bytes(response(&client, RELEASES, 20).await?, 1024 * 1024).await?,
    )?;
    ensure!(
        !release.draft && !release.prerelease,
        "Release is not stable"
    );
    let next = release
        .tag_name
        .strip_prefix('v')
        .context("Invalid release tag")?;
    let next_version = version(next).context("Invalid release version")?;
    if next_version[..2] != current[..2] || next_version[2] <= current[2] {
        return Ok(None);
    }
    let target = match std::env::consts::ARCH {
        "x86_64" => "x86_64-unknown-linux-musl",
        "aarch64" => "aarch64-unknown-linux-musl",
        "arm" => "armv7-unknown-linux-musleabihf",
        _ => anyhow::bail!("Unsupported release architecture"),
    };
    let name = format!("checkin-hub-rs-{target}.tar.gz");
    let digest = release
        .asset(&name)?
        .digest
        .as_deref()
        .and_then(|value| value.strip_prefix("sha256:"))
        .context("Missing SHA-256 asset digest")?;
    ensure!(
        digest.len() == 64
            && digest
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')),
        "Invalid SHA-256 asset digest"
    );
    let signature_name = format!("{name}.sig");
    release.asset(&signature_name)?;
    let key = public_key()?;
    let signature = limited_bytes(
        response(
            &client,
            &format!("{DOWNLOADS}/{}/{signature_name}", release.tag_name),
            30,
        )
        .await?,
        4096,
    )
    .await?;
    let manifest = format!("checkin-hub-rs {} {name} {digest}\n", release.tag_name);
    verify_manifest(&key, std::str::from_utf8(&signature)?, manifest.as_bytes())?;

    let url = format!("{DOWNLOADS}/{}/{name}", release.tag_name);
    let actual =
        archive_digest(response(&client, &url, 120).await?, archive.create(0o600)?).await?;
    ensure!(actual == digest, "Release archive digest mismatch");
    let output = program.create(0o600)?;
    extract_program(File::open(&archive.0)?, &output)?;
    output.set_permissions(fs::Permissions::from_mode(0o755))?;
    output.sync_all()?;
    fs::rename(&program.0, destination)?;
    Ok(Some(next.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_manifest_signed_by_real_usign() {
        const KEY: &str = "untrusted comment: test release key\nRWQkWN0xu8O7gyxB4BxWmCy+k6jXskYnD9iDYaU7swFfJbdvbY1eUwr6\n";
        const SIGNATURE: &str = "untrusted comment: signed by key 2458dd31bbc3bb83\nRWQkWN0xu8O7g/J322RZNYcYZoJEQNABAQoWdG9qj5BFthzy6JIBKs4pSrgFcTNejTe9+llJ7G3JqPns6UTD/AzBDJsilkbHTQM=\n";
        let manifest = format!(
            "checkin-hub-rs v0.3.10 checkin-hub-rs-x86_64-unknown-linux-musl.tar.gz {}\n",
            "a".repeat(64)
        );
        verify_manifest(KEY, SIGNATURE, manifest.as_bytes()).unwrap();
        assert!(verify_manifest(
            KEY,
            SIGNATURE,
            manifest.replace("v0.3.10", "v0.3.11").as_bytes()
        )
        .is_err());
    }

    fn archive(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut archive = tar::Builder::new(encoder);
        for &(name, bytes) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o755);
            archive.append_data(&mut header, name, bytes).unwrap();
        }
        archive.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn extracts_only_the_unique_root_program() {
        let mut output = Vec::new();
        let input = archive(&[
            ("folder/checkin-hub-rs", b"nested"),
            ("./checkin-hub-rs", b"binary"),
        ]);
        extract_program(input.as_slice(), &mut output).unwrap();
        assert_eq!(output, b"binary");
        let input = archive(&[("checkin-hub-rs", b"one"), ("./checkin-hub-rs", b"two")]);
        assert!(extract_program(input.as_slice(), io::sink()).is_err());
        let input = archive(&[("folder/checkin-hub-rs", b"nested")]);
        assert!(extract_program(input.as_slice(), io::sink()).is_err());
    }
}
