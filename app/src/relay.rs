//! The phone relay client. Each laptop keeps one WebSocket open to the mesh's relay (a
//! Cloudflare Durable Object, see `relay/` in the repo). A phone opens
//! `https://<relay>/m/<mesh>/`; the relay passes each request to a connected laptop, which
//! answers it with its own console (the same routes, cookies and checks as on the LAN).
//!
//! Wire protocol: see relay/worker/src/index.js.

use std::{collections::HashMap, sync::Arc, time::Duration};

use anyhow::{Context, Result, anyhow};
use axum::body::Body;
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{Semaphore, mpsc};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest, http::HeaderValue};
use tower::ServiceExt;
use tracing::{info, warn};

use crate::daemon::Daemon;

const CHUNK: usize = 256 * 1024;
const WINDOW: usize = 8;

/// Runs for the life of the daemon: connects whenever the mesh has a relay configured.
pub async fn run(d: Arc<Daemon>) {
    // Two TLS crypto back ends are linked in; pick one for rustls (a no-op if already set).
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut backoff = 2u64;
    loop {
        let changed = d.relay_changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        let Some((url, mesh, secret, _)) = d.relay_config() else {
            changed.await;
            continue;
        };
        let started = std::time::Instant::now();
        tokio::select! {
            r = session(&d, &url, &mesh, &secret) => {
                d.relay_up.store(false, std::sync::atomic::Ordering::SeqCst);
                match r {
                    Ok(()) => info!("relay: disconnected"),
                    Err(e) => warn!("relay: {e:#}"),
                }
            }
            _ = &mut changed => {
                d.relay_up.store(false, std::sync::atomic::Ordering::SeqCst);
                info!("relay: settings changed, reconnecting");
                backoff = 2;
                continue;
            }
        }
        if started.elapsed() > Duration::from_secs(60) {
            backoff = 2;
        }
        tokio::time::sleep(Duration::from_secs(backoff)).await;
        backoff = (backoff * 2).min(60);
    }
}

struct Pending {
    body: Option<mpsc::Sender<Result<axum::body::Bytes, std::io::Error>>>,
    acks: Arc<Semaphore>,
}

async fn session(d: &Arc<Daemon>, url: &str, mesh: &str, secret: &str) -> Result<()> {
    let ws_url = format!(
        "{}/m/{mesh}/_relay?device={}&rev={}",
        url.trim_end_matches('/').replacen("https://", "wss://", 1).replacen("http://", "ws://", 1),
        d.name,
        crate::proto::CONSOLE_REV
    );
    let mut req = ws_url.as_str().into_client_request()?;
    req.headers_mut().insert("Authorization", HeaderValue::from_str(&format!("Bearer {secret}"))?);
    let (ws, _) = tokio::time::timeout(Duration::from_secs(20), tokio_tungstenite::connect_async(req))
        .await
        .map_err(|_| anyhow!("timed out connecting to {url}"))?
        .with_context(|| format!("connecting to {url}"))?;
    info!("relay: connected to {url} (phones: {url}/m/{mesh}/)");
    d.relay_up.store(true, std::sync::atomic::Ordering::SeqCst);
    let (mut sink, mut stream) = ws.split();

    // One writer task; everything else sends through `out`.
    let (out, mut out_rx) = mpsc::channel::<Message>(64);
    let writer = tokio::spawn(async move {
        while let Some(m) = out_rx.recv().await {
            if sink.send(m).await.is_err() {
                break;
            }
        }
    });
    let ping = {
        let out = out.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(25)).await;
                if out.send(Message::Text("ping".into())).await.is_err() {
                    break;
                }
            }
        })
    };

    let router = crate::console::router(d.clone());
    let mut pending: HashMap<String, Pending> = HashMap::new();
    let result = loop {
        let msg = match tokio::time::timeout(Duration::from_secs(90), stream.next()).await {
            Err(_) => break Err(anyhow!("no answer from the relay for 90 s")),
            Ok(None) => break Ok(()),
            Ok(Some(Err(e))) => break Err(e.into()),
            Ok(Some(Ok(m))) => m,
        };
        let Message::Text(t) = msg else {
            if let Message::Close(_) = msg {
                break Ok(());
            }
            continue;
        };
        if t.as_str() == "pong" {
            continue;
        }
        let Ok(f) = serde_json::from_str::<Value>(t.as_str()) else { continue };
        let id = f["id"].as_str().unwrap_or("").to_string();
        match f["t"].as_str() {
            Some("req") => {
                let (tx, rx) = mpsc::channel(WINDOW * 2);
                let acks = Arc::new(Semaphore::new(WINDOW));
                pending.insert(id.clone(), Pending { body: Some(tx), acks: acks.clone() });
                let (router, out) = (router.clone(), out.clone());
                tokio::spawn(async move {
                    if let Err(e) = handle(router, &out, &id, &f, rx, acks).await {
                        let _ = out.send(Message::Text(json!({"t": "err", "id": id, "message": format!("{e:#}")}).to_string().into())).await;
                    }
                });
            }
            Some("body") => {
                if let Some(p) = pending.get_mut(&id) {
                    if let (Some(data), Some(tx)) = (f["data"].as_str(), &p.body)
                        && !data.is_empty()
                        && let Ok(bytes) = B64.decode(data)
                    {
                        let _ = tx.send(Ok(bytes.into())).await;
                    }
                    if f["last"].as_bool() == Some(true) {
                        p.body = None; // ends the request body
                    }
                    let _ = out.send(Message::Text(json!({"t": "ack", "id": id}).to_string().into())).await;
                }
            }
            Some("ack") => {
                if let Some(p) = pending.get(&id) {
                    p.acks.add_permits(1);
                }
            }
            Some("cancel") => {
                if let Some(p) = pending.remove(&id) {
                    p.acks.close();
                }
            }
            Some("done") => {
                pending.remove(&id);
            }
            _ => {}
        }
        // Forget requests whose answer is fully sent (their semaphore is closed by `handle`).
        pending.retain(|_, p| !p.acks.is_closed() || p.body.is_some());
    };
    ping.abort();
    writer.abort();
    result
}

async fn handle(
    router: axum::Router,
    out: &mpsc::Sender<Message>,
    id: &str,
    f: &Value,
    body_rx: mpsc::Receiver<Result<axum::body::Bytes, std::io::Error>>,
    acks: Arc<Semaphore>,
) -> Result<()> {
    let path = f["path"].as_str().unwrap_or("/");
    if !path.starts_with('/') {
        anyhow::bail!("bad path");
    }
    let query = f["query"].as_str().unwrap_or("");
    let uri = if query.is_empty() { path.to_string() } else { format!("{path}?{query}") };
    let mut b = axum::http::Request::builder().method(f["method"].as_str().unwrap_or("GET")).uri(uri);
    if let Some(hs) = f["headers"].as_array() {
        for h in hs {
            if let (Some(k), Some(v)) = (h[0].as_str(), h[1].as_str()) {
                b = b.header(k, v);
            }
        }
    }
    let body = Body::from_stream(tokio_stream_from(body_rx));
    let res = router.oneshot(b.body(body)?).await.map_err(|e| anyhow!("{e}"))?;
    let headers: Vec<(String, String)> =
        res.headers().iter().filter_map(|(k, v)| Some((k.as_str().to_string(), v.to_str().ok()?.to_string()))).collect();
    let send = |v: Value| out.send(Message::Text(v.to_string().into()));
    send(json!({"t": "res", "id": id, "status": res.status().as_u16(), "headers": headers})).await?;
    let mut data = res.into_body().into_data_stream();
    let mut buf: Vec<u8> = Vec::with_capacity(CHUNK);
    loop {
        let finished = match data.next().await {
            Some(Ok(bytes)) => {
                buf.extend_from_slice(&bytes);
                false
            }
            Some(Err(e)) => return Err(anyhow!("{e}")),
            None => true,
        };
        while buf.len() >= CHUNK || finished {
            let n = buf.len().min(CHUNK);
            let chunk: Vec<u8> = buf.drain(..n).collect();
            let last = finished && buf.is_empty();
            acks.acquire().await.map_err(|_| anyhow!("cancelled"))?.forget();
            send(json!({"t": "body", "id": id, "data": B64.encode(&chunk), "last": last})).await?;
            if last {
                break;
            }
        }
        if finished {
            break;
        }
    }
    acks.close();
    Ok(())
}

fn tokio_stream_from<T: Send + 'static>(rx: mpsc::Receiver<T>) -> impl futures_util::Stream<Item = T> {
    futures_util::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|v| (v, rx)) })
}
