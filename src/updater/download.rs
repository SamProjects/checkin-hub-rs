use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::{redirect, Client, Response};
use ring::signature::{UnparsedPublicKey, ED25519};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

const MAX_ARCHIVE: u64 = 64 * 1024 * 1024;
const MAX_EXPANDED: u64 = 128 * 1024 * 1024;
const MAX_VERSION: usize = 3 * 20 + 2;
const MAX_SIGNATURE: usize = 4096;
const FETCH_TIMEOUT: Duration = Duration::from_secs(180);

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
    html_url: String,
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
            .read(true)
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

async fn receive_archive(
    input: &mut (impl AsyncRead + Unpin),
    archive: File,
) -> Result<(File, String)> {
    let mut file = tokio::fs::File::from_std(archive);
    let mut bytes = 0;
    let mut sha = Sha256::new();
    let mut buffer = [0; 16 * 1024];
    loop {
        let length = input.read(&mut buffer).await?;
        if length == 0 {
            break;
        }
        bytes += length as u64;
        ensure!(
            bytes <= MAX_ARCHIVE,
            "Release archive exceeds its size limit"
        );
        sha.update(&buffer[..length]);
        file.write_all(&buffer[..length]).await?;
    }
    file.flush().await?;
    ensure!(bytes != 0, "Empty release archive");
    let mut file = file.into_std().await;
    file.rewind()?;
    Ok((file, hex::encode(sha.finalize())))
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

fn asset_name() -> Result<String> {
    let target = match std::env::consts::ARCH {
        "x86_64" => "x86_64-unknown-linux-musl",
        "aarch64" => "aarch64-unknown-linux-musl",
        "arm" => "armv7-unknown-linux-musleabihf",
        _ => anyhow::bail!("Unsupported release architecture"),
    };
    Ok(format!("checkin-hub-rs-{target}.tar.gz"))
}

fn newer_patch(current: [u64; 3], next: &str) -> Result<bool> {
    let next = version(next).context("Invalid release version")?;
    Ok(next[..2] == current[..2] && next[2] > current[2])
}

// The first byte is 0 for no update, or 1 followed by the version length (u8)
// and signature length (big-endian u16). The version and signature follow,
// then the compressed archive extends to EOF.
async fn read_header(
    input: &mut (impl AsyncRead + Unpin),
    current: [u64; 3],
) -> Result<Option<(String, String)>> {
    match input.read_u8().await? {
        0 => {
            let mut extra = [0];
            ensure!(
                input.read(&mut extra).await? == 0,
                "Unexpected fetch output"
            );
            return Ok(None);
        }
        1 => (),
        _ => anyhow::bail!("Invalid fetch status"),
    }

    let version_len = usize::from(input.read_u8().await?);
    let signature_len = usize::from(input.read_u16().await?);
    ensure!(
        (1..=MAX_VERSION).contains(&version_len) && (1..=MAX_SIGNATURE).contains(&signature_len),
        "Invalid fetch header lengths"
    );
    let mut bytes = vec![0; version_len];
    input.read_exact(&mut bytes).await?;
    let next = String::from_utf8(bytes)?;
    ensure!(newer_patch(current, &next)?, "Unexpected release version");

    let mut signature = vec![0; signature_len];
    input.read_exact(&mut signature).await?;
    Ok(Some((next, String::from_utf8(signature)?)))
}

/// The caller must serialize fetches and own the protected destination directory.
pub async fn fetch(
    current: &str,
    approved: &str,
    destination: &Path,
    service_ids: &str,
) -> Result<()> {
    let installed = version(current).context("Invalid installed version")?;
    let mut child = Command::from(super::service_command(service_ids)?)
        .args(["maintenance", "fetch", service_ids, current, approved])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("Start unprivileged release fetch")?;
    let mut input = child.stdout.take().context("Missing fetch pipe")?;
    let received = tokio::time::timeout(FETCH_TIMEOUT, async {
        let received = match read_header(&mut input, installed).await? {
            Some((next, signature)) => {
                let archive = TempFile::prepare(destination, ".download")?;
                let (file, digest) = receive_archive(&mut input, archive.create(0o600)?).await?;
                Some((next, signature, archive, file, digest))
            }
            None => None,
        };
        ensure!(
            child.wait().await?.success(),
            "Release fetch process failed"
        );
        Ok::<_, anyhow::Error>(received)
    })
    .await;
    let received = match received {
        Ok(Ok(received)) => received,
        Ok(Err(err)) => {
            let _ = child.kill().await;
            return Err(err.context("Read unprivileged release fetch"));
        }
        Err(_) => {
            let _ = child.kill().await;
            anyhow::bail!("Release fetch timed out");
        }
    };
    let Some((next, signature, _archive, file, digest)) = received else {
        anyhow::bail!("Approved release was not fetched");
    };

    let name = asset_name()?;
    let manifest = format!("checkin-hub-rs v{next} {name} {digest}\n");
    verify_manifest(&public_key()?, &signature, manifest.as_bytes())?;

    ensure!(
        next == approved,
        "Fetched release differs from approved version"
    );

    let program = TempFile::prepare(destination, ".extract")?;
    let output = program.create(0o600)?;
    extract_program(file, &output)?;
    output.set_permissions(fs::Permissions::from_mode(0o755))?;
    output.sync_all()?;
    fs::rename(&program.0, destination)?;
    Ok(())
}

pub async fn stream(current: &str, approved: &str) -> Result<()> {
    let current = version(current).context("Invalid installed version")?;
    ensure!(
        newer_patch(current, approved)?,
        "Approved release is not a newer patch"
    );
    let url = format!("{}/tags/v{approved}", crate::release_source::RELEASES);
    let client = client()?;
    let release: Release = serde_json::from_slice(
        &limited_bytes(response(&client, &url, 20).await?, 1024 * 1024).await?,
    )?;
    ensure!(
        !release.draft && !release.prerelease,
        "Release is not stable"
    );
    let next = release
        .tag_name
        .strip_prefix('v')
        .context("Invalid release tag")?;
    ensure!(
        next == approved,
        "Release tag differs from approved version"
    );
    let mut output = io::stdout().lock();

    let name = asset_name()?;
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
    let repository = crate::release_source::repository(&release.html_url, &release.tag_name)
        .context("Unexpected release repository")?;
    let base = format!("https://github.com/{repository}/releases/download/{}", release.tag_name);
    let signature = limited_bytes(
        response(&client, &format!("{base}/{signature_name}"), 30).await?,
        MAX_SIGNATURE,
    )
    .await?;
    let manifest = format!("checkin-hub-rs v{next} {name} {digest}\n");
    verify_manifest(
        &public_key()?,
        std::str::from_utf8(&signature)?,
        manifest.as_bytes(),
    )?;

    let mut archive = response(&client, &format!("{base}/{name}"), 120).await?;
    output.write_all(&[1, next.len() as u8])?;
    output.write_all(&(signature.len() as u16).to_be_bytes())?;
    output.write_all(next.as_bytes())?;
    output.write_all(&signature)?;
    let mut bytes = 0;
    while let Some(chunk) = archive.chunk().await? {
        bytes += chunk.len() as u64;
        ensure!(
            bytes <= MAX_ARCHIVE,
            "Release archive exceeds its size limit"
        );
        output.write_all(&chunk)?;
    }
    ensure!(bytes != 0, "Empty release archive");
    output.flush()?;
    Ok(())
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

    #[tokio::test]
    async fn accepts_only_canonical_newer_patch_headers() {
        let installed = [0, 3, 6];
        let mut correct = b"\x01\x06\x00\x030.3.10sigarchive".as_slice();
        assert_eq!(
            read_header(&mut correct, installed).await.unwrap(),
            Some(("0.3.10".to_owned(), "sig".to_owned()))
        );
        assert_eq!(correct, b"archive");

        for next in ["0.3.6", "0.3.5", "0.3.07", "0.4.0", "1.3.7"] {
            let framed = [&[1, next.len() as u8, 0, 1], next.as_bytes(), b"s"].concat();
            assert!(read_header(&mut framed.as_slice(), installed)
                .await
                .is_err());
        }
    }

    #[tokio::test]
    async fn rejects_malformed_or_trailing_header_data() {
        assert_eq!(
            read_header(&mut b"\x00".as_slice(), [0, 3, 6])
                .await
                .unwrap(),
            None
        );
        for mut invalid in [
            b"".as_slice(),
            b"\x00x",
            b"\x02",
            b"\x01\x3f\x00\x01",
            b"\x01\x05\x10\x01",
            b"\x01\x05\x00\x01",
        ] {
            assert!(read_header(&mut invalid, [0, 3, 6]).await.is_err());
        }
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
