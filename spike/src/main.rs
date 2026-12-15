//! Starling Phase 0 spike.
//!
//! Proves the risky part of the design on real networks:
//!   1. Two devices find each other by public key alone (no IPs, no port forwarding).
//!   2. Messages go both ways, and we can see whether the path is direct or relayed.
//!   3. A big file transfers directly, hash-verified, and resumes after a crash.
//!
//! Throwaway code: no auth, no membership, no durability guarantees beyond the blob store.

use std::{
    path::{Path as FsPath, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use iroh::{
    Endpoint, EndpointId, RelayMode, SecretKey,
    address_lookup::{AddrFilter, DnsAddressLookup, PkarrPublisher, PkarrResolver},
    endpoint::{Connection, presets},
    protocol::{AcceptError, ProtocolHandler, Router},
};
use iroh_blobs::{BlobsProtocol, Hash, api::downloader::DownloadProgressItem, store::fs::FsStore};
use n0_future::StreamExt;
use tokio::io::{AsyncBufReadExt, BufReader};

/// ALPN for our tiny chat protocol. One bi-stream per message: request = text, response = "ok".
const MSG_ALPN: &[u8] = b"starling/spike/msg/0";
const MAX_MSG: usize = 64 * 1024;

#[derive(Parser)]
#[command(name = "starling-spike", about = "Starling Phase 0: P2P messaging + file transfer test")]
struct Cli {
    /// Folder for this node's key and blob store. Use a different one per node on the same machine.
    #[arg(long, global = true, env = "STARLING_SPIKE_DIR")]
    data: Option<PathBuf>,
    /// Disable relays (direct connections only) to see what pure P2P can do on your networks.
    #[arg(long, global = true)]
    no_relay: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print this node's ID (its public key). Share it with the other laptop.
    Id,
    /// Run the node: receive messages, serve shared files. With --peer, type lines to send them.
    ///
    /// In the prompt: plain text = send message, `/paths` = show connection paths,
    /// `/get <HASH> <OUT_FILE>` = download a file the peer shared, `/quit` = exit.
    Up {
        /// The other node's ID, to chat with it.
        #[arg(long)]
        peer: Option<EndpointId>,
        /// Files to share. Each prints a hash the peer can fetch.
        #[arg(long)]
        share: Vec<PathBuf>,
    },
    /// Download a file the peer is sharing. Ctrl-C and re-run to test resume.
    Get { peer: EndpointId, hash: Hash, out: PathBuf },
    /// Send N pings and report round-trip times and the path used.
    Ping {
        peer: EndpointId,
        #[arg(long, default_value_t = 10)]
        count: u32,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn".into()),
        )
        .init();

    let cli = Cli::parse();
    let data = match cli.data {
        Some(d) => d,
        None => home_dir()?.join(".starling-spike"),
    };
    std::fs::create_dir_all(&data)?;

    let node = Node::start(&data, cli.no_relay).await?;
    let res = match cli.cmd {
        Cmd::Id => {
            println!("{}", node.endpoint.id());
            Ok(())
        }
        Cmd::Up { peer, share } => node.up(peer, share).await,
        Cmd::Get { peer, hash, out } => node.get(peer, hash, &out).await,
        Cmd::Ping { peer, count } => node.ping(peer, count).await,
    };
    node.router.shutdown().await.ok();
    // Clean store shutdown writes partial-download state so the next run resumes.
    node.store.shutdown().await.ok();
    res
}

struct Node {
    endpoint: Endpoint,
    store: FsStore,
    router: Router,
}

impl Node {
    async fn start(data: &FsPath, no_relay: bool) -> Result<Self> {
        let secret = load_or_create_key(&data.join("secret.key"))?;
        let mut builder = if no_relay {
            // Pure P2P: no relay. We must then publish our direct IP addresses
            // (iroh hides them by default for privacy), or peers can't find us.
            Endpoint::builder(presets::Minimal)
                .relay_mode(RelayMode::Disabled)
                .address_lookup(PkarrPublisher::n0_dns().addr_filter(AddrFilter::unfiltered()))
                .address_lookup(PkarrResolver::n0_dns())
                .address_lookup(DnsAddressLookup::n0_dns())
        } else {
            Endpoint::builder(presets::N0)
        };
        builder = builder
            .secret_key(secret)
            .alpns(vec![MSG_ALPN.to_vec(), iroh_blobs::ALPN.to_vec()]);
        let endpoint = builder.bind().await.context("binding endpoint")?;

        // FsStore keeps partially downloaded blobs on disk, which is what makes resume work.
        let store = FsStore::load(data.join("blobs")).await.context("opening blob store")?;
        let blobs = BlobsProtocol::new(&store, None);

        let router = Router::builder(endpoint.clone())
            .accept(MSG_ALPN, ChatHandler)
            .accept(iroh_blobs::ALPN, blobs)
            .spawn();

        if !no_relay {
            // Wait (bounded) until we're reachable via our home relay, so our ID is dialable.
            if tokio::time::timeout(Duration::from_secs(15), endpoint.online()).await.is_err() {
                eprintln!("warning: not online with a relay after 15 s; direct paths may still work");
            }
        }
        Ok(Self { endpoint, store, router })
    }

    async fn up(&self, peer: Option<EndpointId>, share: Vec<PathBuf>) -> Result<()> {
        println!("node id: {}", self.endpoint.id());
        for f in &share {
            let abs = std::path::absolute(f)?;
            let size = std::fs::metadata(&abs)?.len();
            println!("hashing {} ({}) ...", abs.display(), human(size));
            let t = Instant::now();
            let tag = self.store.blobs().add_path(abs).await?;
            println!(
                "shared {} in {:.1?}\n  peer runs:  starling-spike get {} {} <OUT_FILE>",
                f.display(),
                t.elapsed(),
                self.endpoint.id(),
                tag.hash
            );
        }

        let Some(peer) = peer else {
            println!("listening. Ctrl-C to stop.");
            tokio::signal::ctrl_c().await?;
            return Ok(());
        };

        println!("connecting to {} ...", peer.fmt_short());
        let t = Instant::now();
        let conn = self.endpoint.connect(peer, MSG_ALPN).await.context("connect")?;
        println!("connected in {:.0?}. {}", t.elapsed(), describe_paths(&conn));
        spawn_path_watcher(conn.clone());
        println!("type a message and press Enter. /paths, /get <HASH> <OUT>, /quit");

        let mut lines = BufReader::new(tokio::io::stdin()).lines();
        loop {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => break,
                line = lines.next_line() => {
                    let Some(line) = line? else { break };
                    let line = line.trim();
                    if line.is_empty() { continue; }
                    if line == "/quit" { break; }
                    if line == "/paths" { println!("{}", describe_paths(&conn)); continue; }
                    if let Some(rest) = line.strip_prefix("/get ") {
                        let mut it = rest.split_whitespace();
                        match (it.next().and_then(|h| h.parse::<Hash>().ok()), it.next()) {
                            (Some(h), Some(out)) => {
                                if let Err(e) = self.get(peer, h, FsPath::new(out)).await {
                                    eprintln!("download failed: {e:#}");
                                }
                            }
                            _ => eprintln!("usage: /get <HASH> <OUT_FILE>"),
                        }
                        continue;
                    }
                    match send_msg(&conn, line).await {
                        Ok(rtt) => println!("  ✓ delivered in {:.0?}  [{}]", rtt, selected_path(&conn)),
                        Err(e) => eprintln!("  ✗ send failed: {e:#}"),
                    }
                }
            }
        }
        conn.close(0u32.into(), b"bye");
        Ok(())
    }

    async fn ping(&self, peer: EndpointId, count: u32) -> Result<()> {
        let t = Instant::now();
        let conn = self.endpoint.connect(peer, MSG_ALPN).await.context("connect")?;
        println!("connected in {:.0?}. {}", t.elapsed(), describe_paths(&conn));
        let mut rtts = Vec::new();
        for i in 0..count {
            let rtt = send_msg(&conn, &format!("ping {i}")).await?;
            println!("ping {i}: {:.0?}  [{}]", rtt, selected_path(&conn));
            rtts.push(rtt);
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        rtts.sort();
        println!(
            "min {:.0?}  median {:.0?}  max {:.0?}\n{}",
            rtts[0],
            rtts[rtts.len() / 2],
            rtts[rtts.len() - 1],
            describe_paths(&conn)
        );
        conn.close(0u32.into(), b"bye");
        Ok(())
    }

    async fn get(&self, peer: EndpointId, hash: Hash, out: &FsPath) -> Result<()> {
        let out = std::path::absolute(out)?;
        // Open a connection on our own ALPN too, just so we can report the path in use.
        let probe = self.endpoint.connect(peer, MSG_ALPN).await.ok();

        let downloader = self.store.downloader(&self.endpoint);
        let mut progress = downloader.download(hash, Some(peer)).stream().await?;
        let start = Instant::now();
        let mut first: Option<u64> = None;
        let mut last_print = Instant::now() - Duration::from_secs(10);
        let mut bytes = 0u64;
        // Sync the store's metadata periodically so a hard crash (kill -9, power loss)
        // can still resume from roughly where it stopped.
        let mut sync_tick = tokio::time::interval(Duration::from_secs(2));
        loop {
            let item = tokio::select! {
                item = progress.next() => match item { Some(i) => i, None => break },
                _ = sync_tick.tick() => { self.store.sync_db().await.ok(); continue; }
                _ = tokio::signal::ctrl_c() => {
                    println!("\ninterrupted at {}. Re-run the same command to resume.", human(bytes));
                    return Ok(());
                }
            };
            match item {
                DownloadProgressItem::Progress(total) => {
                    let base = *first.get_or_insert_with(|| {
                        if total > 0 {
                            println!("resuming: {} already on disk", human(total));
                        }
                        total
                    });
                    bytes = total;
                    if last_print.elapsed() > Duration::from_secs(1) {
                        let secs = start.elapsed().as_secs_f64().max(0.001);
                        let rate = (total - base) as f64 / secs;
                        let path = probe.as_ref().map(selected_path).unwrap_or_default();
                        println!("  {}  {}/s  [{}]", human(total), human(rate as u64), path);
                        last_print = Instant::now();
                    }
                }
                DownloadProgressItem::TryProvider { id, .. } => {
                    println!("trying provider {}", id.fmt_short())
                }
                DownloadProgressItem::ProviderFailed { id, .. } => {
                    eprintln!("provider {} failed", id.fmt_short())
                }
                DownloadProgressItem::PartComplete { .. } => {}
                DownloadProgressItem::Error(e) => bail!("download error: {e:#}"),
                DownloadProgressItem::DownloadError => bail!("download failed"),
            }
        }
        let secs = start.elapsed().as_secs_f64();
        if first.is_none() {
            println!("already fully downloaded");
        }
        println!(
            "downloaded {} in {:.1}s, BLAKE3 verified: {}",
            human(bytes),
            secs,
            hash
        );
        self.store.blobs().export(hash, &out).await?;
        println!("saved to {}", out.display());
        if let Some(c) = probe {
            c.close(0u32.into(), b"bye");
        }
        Ok(())
    }
}

/// Handles incoming chat messages: print them, reply "ok".
#[derive(Debug, Clone)]
struct ChatHandler;

impl ProtocolHandler for ChatHandler {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        let from = conn.remote_id();
        println!("\n← {} connected. {}", from.fmt_short(), describe_paths(&conn));
        spawn_path_watcher(conn.clone());
        loop {
            let (mut send, mut recv) = match conn.accept_bi().await {
                Ok(s) => s,
                Err(_) => break, // connection closed
            };
            let msg = recv.read_to_end(MAX_MSG).await.map_err(AcceptError::from_err)?;
            let text = String::from_utf8_lossy(&msg);
            if !text.starts_with("ping ") {
                println!("← {}: {}", from.fmt_short(), text);
            }
            send.write_all(b"ok").await.map_err(AcceptError::from_err)?;
            send.finish()?;
        }
        println!("← {} disconnected", from.fmt_short());
        Ok(())
    }
}

async fn send_msg(conn: &Connection, text: &str) -> Result<Duration> {
    let t = Instant::now();
    let (mut send, mut recv) = conn.open_bi().await?;
    send.write_all(text.as_bytes()).await?;
    send.finish()?;
    let ack = recv.read_to_end(16).await?;
    if ack != b"ok" {
        bail!("unexpected ack");
    }
    Ok(t.elapsed())
}

/// One-line summary of the path currently carrying data.
fn selected_path(conn: &Connection) -> String {
    conn.paths()
        .iter()
        .find(|p| p.is_selected())
        .map(|p| {
            let kind = if p.is_ip() { "DIRECT" } else if p.is_relay() { "RELAY" } else { "OTHER" };
            format!("{kind} rtt {:.0?}", p.rtt())
        })
        .unwrap_or_else(|| "no path".into())
}

/// All known paths, marking the selected one.
fn describe_paths(conn: &Connection) -> String {
    let paths = conn.paths();
    let parts: Vec<String> = paths
        .iter()
        .map(|p| {
            let kind = if p.is_ip() { "direct" } else if p.is_relay() { "relay" } else { "other" };
            format!(
                "{}{} {:?} rtt {:.0?}",
                if p.is_selected() { "*" } else { " " },
                kind,
                p.remote_addr(),
                p.rtt()
            )
        })
        .collect();
    format!("paths: [{}]", parts.join(", "))
}

/// Print whenever the selected path changes, e.g. relay → direct after hole punching.
fn spawn_path_watcher(conn: Connection) {
    tokio::spawn(async move {
        let mut last = String::new();
        let mut stream = conn.paths_stream();
        while let Some(list) = stream.next().await {
            let now = list
                .iter()
                .find(|p| p.is_selected())
                .map(|p| if p.is_ip() { "DIRECT" } else { "RELAY" })
                .unwrap_or("none")
                .to_string();
            if now != last {
                println!("  ~ path to {} is now {}", conn.remote_id().fmt_short(), now);
                last = now;
            }
        }
    });
}

fn load_or_create_key(path: &FsPath) -> Result<SecretKey> {
    if path.exists() {
        let bytes = std::fs::read(path)?;
        let arr: [u8; 32] = bytes.as_slice().try_into().context("bad key file")?;
        return Ok(SecretKey::from_bytes(&arr));
    }
    let key = SecretKey::generate();
    std::fs::write(path, key.to_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(key)
}

fn home_dir() -> Result<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from).context("HOME not set")
}

fn human(n: u64) -> String {
    const U: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.1} {}", U[i])
}
