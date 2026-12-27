use crate::cli::Config;
use google_cloud_auth::credentials::{Credentials, service_account};
use google_cloud_secretmanager_v1::{client::SecretManagerService, model::SecretPayload};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::OsStringExt;

fn from_key_file(path: &OsStr) -> Result<Credentials, &'static str> {
    let data = fs::read(path).map_err(|_| "cannot read service account key file")?;
    let json: serde_json::Value =
        serde_json::from_slice(&data).map_err(|_| "invalid service account key file")?;
    if json.get("type").and_then(serde_json::Value::as_str) != Some("service_account") {
        return Err("expected a service account key file");
    }
    service_account::Builder::new(json)
        .build()
        .map_err(|_| "invalid service account key file")
}

pub async fn load(cfg: &Config) -> Result<Vec<(&str, OsString)>, String> {
    let mut builder = SecretManagerService::builder();
    if let Some(path) = cfg.key_file.as_deref() {
        builder = builder.with_credentials(from_key_file(path)?);
    }
    let client = builder.build().await.map_err(|_| {
        if cfg.key_file.is_some() {
            "cannot initialize Secret Manager client, check the service account key file"
        } else {
            "cannot initialize Secret Manager client, check Application Default Credentials"
        }
    })?;
    access_versions(cfg, &client).await
}

async fn access_versions<'a>(
    cfg: &'a Config,
    client: &SecretManagerService,
) -> Result<Vec<(&'a str, OsString)>, String> {
    let mut values = Vec::with_capacity(cfg.mappings.len());
    let mut cache = HashMap::<&str, OsString>::new();
    for mapping in &cfg.mappings {
        let value = match cache.get(mapping.version.as_str()) {
            Some(value) => value.clone(),
            None => {
                let response = client
                    .access_secret_version()
                    .set_name(&mapping.version)
                    .send()
                    .await
                    .map_err(|error| {
                        // Service errors can contain credential or resource details.
                        // Only include the stable RPC status code when one is present.
                        match error.status() {
                            Some(status) => format!(
                                "{}: Secret Manager access failed ({:?})",
                                mapping.name, status.code
                            ),
                            None => format!("{}: Secret Manager access failed", mapping.name),
                        }
                    })?;
                let value = decode(response.payload.as_ref())
                    .map_err(|error| format!("{}: {error}", mapping.name))?;
                cache.insert(&mapping.version, value.clone());
                value
            }
        };
        values.push((mapping.name.as_str(), value));
    }
    Ok(values)
}

fn decode(payload: Option<&SecretPayload>) -> Result<OsString, &'static str> {
    let payload = payload.ok_or("empty secret payload")?;
    if payload.data.is_empty() {
        return Err("empty secret payload");
    }
    if payload.data_crc32c != Some(i64::from(crc32c::crc32c(&payload.data))) {
        return Err("missing or invalid CRC32C checksum");
    }
    if payload.data.contains(&0) {
        return Err("secret contains a NUL byte");
    }
    Ok(OsString::from_vec(payload.data.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Mapping;
    use google_cloud_auth::credentials::anonymous;
    use std::os::unix::ffi::OsStrExt;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    #[test]
    fn reads_secret_over_http1_rest() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(5), verify_rest_transport())
                    .await
                    .expect("REST request did not complete");
            });
    }

    async fn verify_rest_transport() {
        const REFERENCE: &str = "projects/fixture/secrets/example/versions/1";
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            drop(listener);

            let mut socket = BufReader::new(socket);
            let mut line = String::new();
            socket.read_line(&mut line).await.unwrap();
            let fields: Vec<_> = line.split_ascii_whitespace().collect();
            let [method, target, protocol] = fields.as_slice() else {
                panic!("expected an HTTP/1.1 request line");
            };
            assert_eq!(*method, "GET");
            assert_eq!(*protocol, "HTTP/1.1");
            assert_eq!(
                target.split('?').next().unwrap(),
                format!("/v1/{REFERENCE}:access")
            );

            loop {
                line.clear();
                assert_ne!(
                    socket.read_line(&mut line).await.unwrap(),
                    0,
                    "incomplete headers"
                );
                if line == "\r\n" {
                    break;
                }
            }
            let json = serde_json::json!({
                "name": REFERENCE,
                "payload": {
                    "data": "dmFsdWUK",
                    "dataCrc32c": crc32c::crc32c(b"value\n").to_string(),
                }
            })
            .to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json}",
                json.len(),
            );
            socket
                .get_mut()
                .write_all(response.as_bytes())
                .await
                .unwrap();
        });
        let client = SecretManagerService::builder()
            .with_endpoint(endpoint)
            .with_credentials(anonymous::Builder::new().build())
            .build()
            .await
            .unwrap();
        let cfg = Config {
            key_file: None,
            mappings: ["FIRST", "SECOND"]
                .into_iter()
                .map(|name| Mapping::new(name.into(), REFERENCE.into()).unwrap())
                .collect(),
            timeout: Duration::from_secs(5),
            command: Vec::new(),
        };
        let values = access_versions(&cfg, &client).await;
        server.await.unwrap();
        assert_eq!(
            values.unwrap(),
            vec![("FIRST", "value\n".into()), ("SECOND", "value\n".into())],
        );
    }

    #[test]
    fn requires_valid_crc_and_preserves_non_utf8_and_newline() {
        let data = b"\xff fixture\n";
        let payload = SecretPayload::new()
            .set_data(data.as_slice())
            .set_data_crc32c(i64::from(crc32c::crc32c(data)));
        assert_eq!(decode(Some(&payload)).unwrap().as_bytes(), data);
        assert!(decode(Some(&payload.clone().set_data_crc32c(0))).is_err());
        assert!(decode(Some(&SecretPayload::new().set_data(data.as_slice()))).is_err());
        assert!(decode(None).is_err());
        let nul = b"a\0b";
        let payload = SecretPayload::new()
            .set_data(nul.as_slice())
            .set_data_crc32c(i64::from(crc32c::crc32c(nul)));
        assert_eq!(
            decode(Some(&payload)).unwrap_err(),
            "secret contains a NUL byte"
        );
    }
}
