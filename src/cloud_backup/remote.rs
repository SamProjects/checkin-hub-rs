use super::*;
use reqwest::{Client, Method, RequestBuilder, Response, Url};
use serde_json::{json, Value};
use std::time::Duration;

async fn read(mut res: Response) -> Result<Value> {
    ensure!(res.status().is_success(), "请求失败");
    let mut bytes = Vec::new();
    while let Some(c) = res.chunk().await? {
        ensure!(bytes.len() + c.len() <= 65536, "元数据过大");
        bytes.extend_from_slice(&c)
    }
    Ok(serde_json::from_slice(&bytes)?)
}
fn field(v: &Value, key: &str) -> Result<String> {
    Ok(v[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("缺少元数据")?
        .to_owned())
}
pub struct Session {
    client: Client,
    store: Store,
    access: String,
    base: Url,
}
impl Session {
    pub async fn open(db: &Database, stores: &mut Stores, target: &Destination) -> Result<Self> {
        let a = stores
            .accounts
            .iter_mut()
            .find(|a| a.id == target.id)
            .context("未配置存储")?;
        a.validate()?;
        let client = Client::builder()
            .https_only(true)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(900))
            .build()?;
        let mut access = String::new();
        let google = a.kind == "google";
        let mut base = if google || a.kind == "onedrive" {
            let token_url = if google {
                "https://oauth2.googleapis.com/token"
            } else {
                "https://login.microsoftonline.com/common/oauth2/v2.0/token"
            };
            let mut form = vec![
                ("grant_type", "refresh_token"),
                ("refresh_token", a.token.as_str()),
                ("client_id", a.user.as_str()),
            ];
            if !a.secret.is_empty() {
                form.push(("client_secret", a.secret.as_str()))
            }
            let token = read(
                client
                    .post(token_url)
                    .form(&form)
                    .timeout(Duration::from_secs(30))
                    .send()
                    .await?,
            )
            .await?;
            access = field(&token, "access_token")?;
            if let Ok(rotated) = field(&token, "refresh_token") {
                a.token = rotated
            }
            Url::parse(if google {
                "https://www.googleapis.com/drive/v3/files/"
            } else {
                "https://graph.microsoft.com/v1.0/me/drive/root:/"
            })?
        } else {
            Url::parse(&a.endpoint)?
        };
        if !google {
            let mut seg = base
                .path_segments_mut()
                .map_err(|_| anyhow::anyhow!("地址无效"))?;
            seg.pop_if_empty();
            if a.kind == "s3" {
                seg.push(&a.bucket);
            }
            seg.extend(target.path.split('/').filter(|s| !s.is_empty()));
        }
        let store = a.clone();
        if google || store.kind == "onedrive" {
            stores.save(db)?
        }
        Ok(Self {
            client,
            store,
            access,
            base,
        })
    }
    fn url(&self, name: &str) -> Url {
        let mut u = self.base.clone();
        u.path_segments_mut().unwrap().pop_if_empty().push(name);
        u
    }
    async fn send(&self, b: RequestBuilder) -> Result<Response> {
        let a = &self.store;
        let mut req = match a.kind.as_str() {
            "google" | "onedrive" => b.bearer_auth(&self.access),
            "webdav" => b.basic_auth(&a.user, Some(&a.secret)),
            _ => b,
        }
        .build()?;
        use reqsign::*;
        match a.kind.as_str() {
            "s3" => AwsV4Signer::new("s3", &a.region).sign(
                &mut req,
                &AwsCredential {
                    access_key_id: a.user.clone(),
                    secret_access_key: a.secret.clone(),
                    session_token: None,
                    expires_in: None,
                },
            )?,
            "oss" => AliyunOssSigner::new(&a.bucket).sign(
                &mut req,
                &AliyunCredential {
                    access_key_id: a.user.clone(),
                    access_key_secret: a.secret.clone(),
                    security_token: None,
                    expires_in: None,
                },
            )?,
            "cos" => TencentCosSigner::new().sign(
                &mut req,
                &TencentCosCredential {
                    secret_id: a.user.clone(),
                    secret_key: a.secret.clone(),
                    security_token: None,
                    expires_in: None,
                },
            )?,
            _ => {}
        }
        Ok(self.client.execute(req).await?)
    }
    pub async fn upload(&self, r: &Record, path: &Path) -> Result<String> {
        let body = reqwest::Body::wrap_stream(tokio_util::io::ReaderStream::new(
            tokio::fs::File::open(path).await?,
        ));
        let upload = |b: RequestBuilder| {
            b.header("content-length", r.size)
                .header("content-type", "application/octet-stream")
                .body(body)
        };
        let url = self.url(&r.name);
        match self.store.kind.as_str() {
            "google" => {
                let mut meta = json!({"name":r.name});
                if !r.folder.is_empty() {
                    ensure!(!r.folder.contains('/'), "需填写文件夹 ID");
                    meta["parents"] = json!([r.folder]);
                }
                let start=self.send(self.client.post(self.base.join("/upload/drive/v3/files?uploadType=resumable&fields=id,size,sha256Checksum")?).json(&meta)).await?;
                ensure!(start.status().is_success(), "无法创建会话");
                let session = Url::parse(
                    start
                        .headers()
                        .get("location")
                        .context("无上传会话")?
                        .to_str()?,
                )?;
                ensure!(session.origin() == self.base.origin(), "无效上传地址");
                let result = read(self.send(upload(self.client.put(session))).await?).await?;
                ensure!(
                    field(&result, "size")? == r.size.to_string()
                        && field(&result, "sha256Checksum")?.eq_ignore_ascii_case(&r.sha),
                    "云端校验失败"
                );
                field(&result, "id")
            }
            "onedrive" => {
                let result = read(
                    self.send(upload(
                        self.client
                            .put(format!("{url}:/content"))
                            .header("if-none-match", "*"),
                    ))
                    .await?,
                )
                .await?;
                ensure!(
                    result["size"].as_u64() == Some(r.size) && result["name"] == r.name,
                    "云端校验失败"
                );
                field(&result, "id")
            }
            _ => {
                let result = self
                    .send(upload(
                        self.client.put(url.clone()).header("if-none-match", "*"),
                    ))
                    .await?;
                ensure!(result.status().is_success(), "上传失败");
                let stat = self.send(self.client.head(url)).await?;
                ensure!(
                    stat.status().is_success()
                        && stat.headers().get("content-length").and_then(|h| h
                            .to_str()
                            .ok()?
                            .parse::<u64>()
                            .ok())
                            == Some(r.size),
                    "云端长度校验失败"
                );
                Ok(stat
                    .headers()
                    .get("etag")
                    .and_then(|s| s.to_str().ok())
                    .unwrap_or_default()
                    .to_owned())
            }
        }
    }
    pub async fn remove(&self, r: &Record) -> Result<()> {
        let req = match self.store.kind.as_str() {
            "google" => self.client.delete(self.url(&r.object)),
            "onedrive" => {
                let mut url = Url::parse("https://graph.microsoft.com/v1.0/me/drive/items/")?;
                url.path_segments_mut()
                    .unwrap()
                    .pop_if_empty()
                    .push(&r.object);
                self.client.delete(url)
            }
            _ => {
                let url = self.url(&r.name);
                let stat = self.send(self.client.head(url.clone())).await?;
                if stat.status() == 404 {
                    return Ok(());
                }
                ensure!(
                    stat.status().is_success()
                        && !r.object.is_empty()
                        && stat.headers().get("etag").and_then(|h| h.to_str().ok())
                            == Some(r.object.as_str()),
                    "文件已被替换或无 ETag"
                );
                self.client
                    .request(Method::DELETE, url)
                    .header("if-match", &r.object)
            }
        };
        let result = self.send(req).await?;
        ensure!(
            result.status().is_success() || result.status() == 404,
            "未能清理旧备份"
        );
        Ok(())
    }
}
impl Session {
    pub async fn test(&self) -> Result<()> {
        let request = match self.store.kind.as_str() {
            "google" => self
                .client
                .get("https://www.googleapis.com/drive/v3/about?fields=user"),
            "onedrive" => self
                .client
                .get("https://graph.microsoft.com/v1.0/me/drive/root"),
            "webdav" => self
                .client
                .request(Method::from_bytes(b"PROPFIND")?, self.base.clone())
                .header("Depth", "0"),
            _ => self.client.head(self.base.clone()),
        };
        ensure!(self.send(request).await?.status().is_success(), "连接失败");
        Ok(())
    }
}

impl Session {
    pub async fn retrieve(&self, r: &Record, dest: &Path) -> Result<()> {
        use tokio::io::AsyncWriteExt;
        let mut result = match self.store.kind.as_str() {
            "google" => {
                self.send(
                    self.client
                        .get(self.url(&r.object))
                        .query(&[("alt", "media")]),
                )
                .await?
            }
            "onedrive" => {
                let mut url = Url::parse("https://graph.microsoft.com/v1.0/me/drive/items/")?;
                url.path_segments_mut()
                    .unwrap()
                    .pop_if_empty()
                    .push(&r.object)
                    .push("content");
                let res = self.send(self.client.get(url)).await?;
                if res.status() == 302 {
                    let loc = Url::parse(
                        res.headers()
                            .get("location")
                            .context("无下载链接")?
                            .to_str()?,
                    )?;
                    ensure!(
                        loc.scheme() == "https"
                            && loc.domain().is_some_and(|host| [
                                ".sharepoint.com",
                                ".1drv.com",
                                ".onedrive.com",
                                ".live.com"
                            ]
                            .iter()
                            .any(|s| host.ends_with(s))),
                        "下载域名无效"
                    );
                    self.client.get(loc).send().await?
                } else {
                    res
                }
            }
            _ => self.send(self.client.get(self.url(&r.name))).await?,
        };
        ensure!(result.status() == 200, "读取备份失败");
        let mut out = tokio::fs::File::from_std(new_file(dest)?);
        let mut hash = Sha256::new();
        let mut size = 0;
        while let Some(chunk) = result.chunk().await? {
            size += chunk.len() as u64;
            ensure!(size <= r.size, "文件过大");
            hash.update(&chunk);
            out.write_all(&chunk).await?;
        }
        out.flush().await?;
        ensure!(
            size == r.size && hex::encode(hash.finalize()) == r.sha,
            "备份校验失败"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Bytes, http::HeaderMap, routing::put, Router};
    #[tokio::test]
    async fn drive_uploads_validate_remote_metadata() -> Result<()> {
        use axum::{routing::post, Json};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = Url::parse(&format!("http://{}/", listener.local_addr()?))?;
        let location = base.join("upload-body")?.to_string();
        let app=Router::new()
 .route("/upload/drive/v3/files",post(move |headers:HeaderMap,Json(body):Json<Value>|async move{
 assert_eq!(headers["authorization"],"Bearer fixture");
 assert_eq!(body["parents"][0],"folder");
 [("location",location)]
 }))
 .route("/upload-body",put(|body:Bytes|async move{
 Json(json!({"id":"google-id","size":body.len().to_string(),"sha256Checksum":hex::encode(Sha256::digest(&body))}))
 }))
 .route("/backup.age:/content",put(|headers:HeaderMap,body:Bytes|async move{
 assert_eq!(headers["authorization"],"Bearer fixture");
 Json(json!({"id":"onedrive-id","name":"backup.age","size":body.len()}))
 }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dir = Stage(
            std::env::temp_dir().join(format!("checkin-test-{:032x}", rand::random::<u128>())),
        );
        fs::create_dir(&dir.0)?;
        let file = dir.0.join("file");
        fs::write(&file, b"age payload")?;
        for kind in ["google", "onedrive"] {
            let store = Store {
                kind: kind.into(),
                ..Default::default()
            };
            let session = Session {
                client: Client::builder().no_proxy().build()?,
                store,
                access: "fixture".into(),
                base: base.clone(),
            };
            let record = Record {
                name: "backup.age".into(),
                target: "id".into(),
                folder: "folder".into(),
                stamp: String::new(),
                size: 11,
                sha: digest(&file)?,
                object: String::new(),
            };
            assert_eq!(session.upload(&record, &file).await?, format!("{kind}-id"));
        }
        server.abort();
        Ok(())
    }
    #[tokio::test]
    async fn upload_download_and_conditional_cleanup() -> Result<()> {
        let route = put(|headers: HeaderMap, body: Bytes| async move {
            assert!(headers.contains_key("authorization"));
            assert_eq!(body.as_ref(), b"age payload");
            assert_eq!(headers["if-none-match"], "*");
            "ok"
        })
        .get(|| async { ([("etag", "\"v1\"")], "age payload") })
        .delete(|headers: HeaderMap| async move {
            assert_eq!(headers["if-match"], "\"v1\"");
            "ok"
        });
        let app = Router::new().route("/backup.age", route);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base = Url::parse(&format!("http://{}/", listener.local_addr()?))?;
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dir = Stage(
            std::env::temp_dir().join(format!("checkin-test-{:032x}", rand::random::<u128>())),
        );
        fs::create_dir(&dir.0)?;
        let file = dir.0.join("file");
        fs::write(&file, b"age payload")?;
        for kind in ["webdav", "s3", "oss", "cos"] {
            let store = Store {
                kind: kind.into(),
                user: "fixture".into(),
                secret: "test".into(),
                region: "us-east-1".into(),
                bucket: "bucket".into(),
                ..Default::default()
            };
            let session = Session {
                client: Client::builder().no_proxy().build()?,
                store,
                access: String::new(),
                base: base.clone(),
            };
            let mut record = Record {
                name: "backup.age".into(),
                target: "id".into(),
                folder: String::new(),
                stamp: String::new(),
                size: 11,
                sha: digest(&file)?,
                object: String::new(),
            };
            record.object = session.upload(&record, &file).await?;
            assert_eq!(record.object, "\"v1\"");
            session.retrieve(&record, &dir.0.join(kind)).await?;
            session.remove(&record).await?;
            record.object = "\"changed\"".into();
            assert!(session.remove(&record).await.is_err());
        }
        server.abort();
        Ok(())
    }
}
