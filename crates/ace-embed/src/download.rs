//! Model download (feature `download`). Only `ace embed` downloads. Files come from
//! `https://huggingface.co/<repo>/resolve/main/<file>` into `<cache>/<repo>/<file>`, written as
//! a temporary file per process and thread, then renamed into place after completion. A
//! file that is already present is not fetched again. Proxy settings come with the request
//! ([`Network`]: the client's `ALL_PROXY`, `HTTPS_PROXY`, `HTTP_PROXY`, `NO_PROXY`), TLS trust
//! from the platform's root store.

use crate::files::model_file_path;
use crate::{EmbedError, Network};
use ace_core::embedding::EmbedModel;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use ureq::config::Config;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

/// Hub base URL; `ACE_HF_ENDPOINT` overrides it (tests, mirrors).
fn endpoint(network: &Network) -> String {
    match network.endpoint.as_deref() {
        Some(value) if !value.trim().is_empty() => value.trim().trim_end_matches('/').to_string(),
        _ => "https://huggingface.co".to_string(),
    }
}

/// Whether `host` matches a `NO_PROXY` list (exact host, `.suffix` or `suffix`, or `*`).
pub fn bypasses_proxy(no_proxy: &str, host: &str) -> bool {
    no_proxy
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .any(|entry| {
            let suffix = entry.trim_start_matches('.');
            entry == "*" || host == suffix || host.ends_with(&format!(".{suffix}"))
        })
}

/// The host of an `http(s)://host[:port]/...` URL.
fn url_host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split('/').next().unwrap_or(rest);
    authority
        .rsplit_once(':')
        .map_or(authority, |(host, _)| host)
}

/// The URL of one repository file at revision `main`.
pub fn file_url(base: &str, repo: &str, file: &str) -> String {
    format!("{base}/{repo}/resolve/main/{file}")
}

/// The partial-file name used while `path` downloads.
pub fn part_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    // Concurrent model loads can share a process and cache on a cold start.
    name.push(format!(
        ".part-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    path.with_file_name(name)
}

fn agent(network: &Network, base: &str) -> ureq::Agent {
    let proxy = network
        .proxy
        .as_deref()
        .filter(|_| {
            !network
                .no_proxy
                .as_deref()
                .is_some_and(|list| bypasses_proxy(list, url_host(base)))
        })
        .and_then(|url| ureq::Proxy::new(url).ok());
    let config = Config::builder()
        .proxy(proxy)
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::Rustls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .build();
    ureq::Agent::new_with_config(config)
}

/// Fetches every file of `required` that is missing under `<cache_dir>/<repo>/`, in order,
/// calling `notify` with one `[ace] downloading <repo>/<file> (<MB> MB)…` line before each.
/// A failure is a [`EmbedError::Runtime`] with the failure's text (the caller wraps it in
/// `Unavailable` with [`EmbedError::while_loading`]).
pub fn fetch_missing(
    cache_dir: &Path,
    model: &EmbedModel,
    required: &[&str],
    network: &Network,
    notify: &dyn Fn(&str),
) -> Result<(), EmbedError> {
    let base = endpoint(network);
    let agent = agent(network, &base);
    for file in required {
        let path = model_file_path(cache_dir, model, file);
        if path.is_file() {
            continue;
        }
        fetch_one(
            &agent,
            &file_url(&base, model.repo, file),
            &path,
            &format!("{}/{file}", model.repo),
            notify,
        )?;
    }
    Ok(())
}

fn fetch_one(
    agent: &ureq::Agent,
    url: &str,
    path: &Path,
    label: &str,
    notify: &dyn Fn(&str),
) -> Result<(), EmbedError> {
    let mut response = agent
        .get(url)
        .call()
        .map_err(|error| EmbedError::Runtime(format!("download of {url} failed: {error}")))?;
    let expected: Option<u64> = response
        .headers()
        .get("content-length")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok());
    match expected {
        Some(bytes) => notify(&format!(
            "[ace] downloading {label} ({:.1} MB)\u{2026}",
            bytes as f64 / 1_000_000.0
        )),
        None => notify(&format!("[ace] downloading {label}\u{2026}")),
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            EmbedError::Runtime(format!("cannot create {}: {error}", parent.display()))
        })?;
    }
    let part = part_path(path);
    let copied = (|| -> Result<u64, EmbedError> {
        let mut out = fs::File::create(&part).map_err(|error| {
            EmbedError::Runtime(format!("cannot write {}: {error}", part.display()))
        })?;
        let mut reader = response.body_mut().with_config().limit(u64::MAX).reader();
        let mut buffer = vec![0u8; 256 * 1024];
        let mut total = 0u64;
        loop {
            let read = reader.read(&mut buffer).map_err(|error| {
                EmbedError::Runtime(format!("download of {url} interrupted: {error}"))
            })?;
            if read == 0 {
                break;
            }
            out.write_all(&buffer[..read]).map_err(|error| {
                EmbedError::Runtime(format!("cannot write {}: {error}", part.display()))
            })?;
            total += read as u64;
        }
        out.flush().map_err(|error| {
            EmbedError::Runtime(format!("cannot write {}: {error}", part.display()))
        })?;
        Ok(total)
    })();
    let finish = |copied: u64| -> Result<(), EmbedError> {
        if let Some(expected) = expected
            && expected != copied
        {
            return Err(EmbedError::Runtime(format!(
                "download of {url} was cut short ({copied} of {expected} bytes)"
            )));
        }
        fs::rename(&part, path).map_err(|error| {
            EmbedError::Runtime(format!(
                "cannot move {} to {}: {error}",
                part.display(),
                path.display()
            ))
        })
    };
    match copied.and_then(finish) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = fs::remove_file(&part);
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn urls_and_part_names() {
        assert_eq!(
            file_url(
                "https://huggingface.co",
                "Snowflake/snowflake-arctic-embed-xs",
                "onnx/model_quantized.onnx"
            ),
            "https://huggingface.co/Snowflake/snowflake-arctic-embed-xs/resolve/main/onnx/model_quantized.onnx"
        );
        let part = part_path(Path::new("/c/m/onnx/model.onnx"));
        let name = part.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with(&format!("model.onnx.part-{}-", std::process::id())));
        let other = std::thread::spawn(|| part_path(Path::new("/c/m/onnx/model.onnx")))
            .join()
            .unwrap();
        assert_ne!(part, other);
        assert_eq!(part.parent(), Path::new("/c/m/onnx").into());
    }

    /// A one-shot HTTP server: answers each GET with `body` (or 404 for `/missing`), counting hits.
    fn serve(body: &'static [u8], hits: &'static AtomicUsize) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut request_line = String::new();
                reader.read_line(&mut request_line).unwrap();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                }
                hits.fetch_add(1, Ordering::SeqCst);
                let reply = if request_line.contains("/missing") {
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_vec()
                } else {
                    let mut reply = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                    .into_bytes();
                    reply.extend_from_slice(body);
                    reply
                };
                let _ = stream.write_all(&reply);
            }
        });
        format!("http://{address}")
    }

    #[test]
    fn present_files_are_never_fetched() {
        let model =
            ace_core::embedding::embed_model("Snowflake/snowflake-arctic-embed-xs").unwrap();
        let dir = std::env::temp_dir().join(format!("ace-embed-skip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let required = crate::files::required_files(model, model.quantized_model);
        for file in &required {
            let path = model_file_path(&dir, model, file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"x").unwrap();
        }
        let called = std::cell::Cell::new(false);
        // Every file exists, so no request is made (this test has no network) and nothing is
        // announced.
        fetch_missing(&dir, model, &required, &Network::default(), &|_| {
            called.set(true)
        })
        .unwrap();
        assert!(!called.get());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn downloads_through_part_files_and_skips_present_files() {
        static HITS: AtomicUsize = AtomicUsize::new(0);
        let base = serve(b"model-bytes", &HITS);
        let dir = std::env::temp_dir().join(format!("ace-embed-dl-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let target = dir.join("repo/onnx/m.onnx");
        let lines = std::cell::RefCell::new(Vec::new());
        let notify = |line: &str| lines.borrow_mut().push(line.to_string());
        let agent = agent(&Network::default(), &base);
        fetch_one(
            &agent,
            &format!("{base}/repo/m.onnx"),
            &target,
            "repo/onnx/m.onnx",
            &notify,
        )
        .unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"model-bytes");
        assert!(!part_path(&target).exists());
        assert_eq!(
            lines.borrow().as_slice(),
            ["[ace] downloading repo/onnx/m.onnx (0.0 MB)\u{2026}"]
        );
        // A failing download leaves neither the final file nor a part file.
        let other = dir.join("repo/onnx/gone.onnx");
        let error =
            fetch_one(&agent, &format!("{base}/missing"), &other, "x", &notify).unwrap_err();
        assert!(
            error
                .message()
                .starts_with(&format!("download of {base}/missing failed: ")),
            "{error}"
        );
        assert!(!other.exists() && !part_path(&other).exists());
        assert_eq!(HITS.load(Ordering::SeqCst), 2);
        fs::remove_dir_all(&dir).unwrap();
    }
}
