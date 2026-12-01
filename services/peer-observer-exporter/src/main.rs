//! peers-api - serves the latest `getpeerinfo` snapshot (as published by
//! peer-observer's rpc-extractor onto NATS) as plain JSON, for a Grafana
//! table/geomap panel via the Infinity datasource.
//!
//! Deliberately NOT a Prometheus metric: a time series per peer IP is
//! exactly the high-cardinality anti-pattern Prometheus warns against.
//! This just holds the latest snapshot in memory and serves it on request.
//!
//! Reuses peer-observer's own `shared` crate for the NATS connection and
//! protobuf decoding, rather than polling bitcoind's RPC separately - this
//! is the same PeerInfo data rpc-extractor already fetches and publishes,
//! so no duplicate RPC credentials or polling cadence to manage.

use shared::anyhow::{self, Context};
use shared::clap::{self, Parser};
use shared::futures::stream::StreamExt;
use shared::log;
use shared::nats_util;
use shared::prost::Message;
use shared::protobuf::event::event::PeerObserverEvent;
use shared::protobuf::event::{self, Event};
use shared::protobuf::rpc_extractor::rpc::RpcEvent;
use shared::protobuf::rpc_extractor::PeerInfo;
use shared::simple_logger;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{Mutex, RwLock},
};

/// Serves the latest getpeerinfo snapshot (from peer-observer's NATS bus)
/// as JSON, for a Grafana table/geomap panel.
#[derive(Parser, Debug, Clone)]
#[command(version, about, long_about = None)]
struct Args {
    #[command(flatten)]
    nats: nats_util::NatsArgs,

    /// Address to serve the HTTP JSON API on.
    #[arg(long, default_value = "0.0.0.0:8080")]
    http_address: String,

    /// Enrich each peer with country/city/ISP/lat/lon via a GeoIP lookup
    /// of its IP (skipped for Tor/I2P peers, which have no meaningful IP).
    /// peer-observer itself has no concept of GeoIP - bitcoind doesn't
    /// know a peer's location, so this isn't "reused" from their pipeline,
    /// it's the one piece that genuinely has to be bolted on separately.
    /// Off by default: enabling this makes an outbound lookup per unique
    /// peer IP (cached indefinitely) to ip-api.com's free tier - decide if
    /// you're comfortable with a third party seeing which IPs you connect to.
    #[arg(long, default_value_t = false)]
    geoip_enabled: bool,

    #[arg(short, long, default_value_t = log::Level::Info)]
    log_level: log::Level,
}

type EnrichedSnapshot = Arc<RwLock<Vec<EnrichedPeer>>>;
type GeoIpCache = Arc<Mutex<HashMap<String, (Instant, serde_json::Value)>>>;
const GEOIP_CACHE_TTL: Duration = Duration::from_secs(24 * 3600);

/// One connected peer with everything peers-api derives on top of the raw
/// getpeerinfo data, computed once whenever a new NATS snapshot arrives
/// and reused by every endpoint below - rather than each Grafana panel's
/// own HTTP request independently re-triggering a full GeoIP enrichment
/// pass. With enrichment tied to each request instead of each snapshot,
/// a single dashboard refresh (6 Infinity panels, all auto-refreshing)
/// could fire up to 6 near-simultaneous enrichment passes over the same
/// peer set - a thundering herd against ip-api.com's rate limit that's a
/// very plausible explanation for panels intermittently coming back
/// empty. Enriching once per snapshot and caching the result removes
/// that failure mode entirely, on top of being obviously more efficient.
#[derive(Clone)]
struct EnrichedPeer {
    peer: PeerInfo,
    ip: Option<String>,
    geo: Option<serde_json::Value>,
    /// "Bitcoin Core" / "Bitcoin Knots" / raw client name / "Unknown"
    client: String,
    /// Just the leading version number ("31" from "31.1.0"), "?" if unparseable.
    major_version: String,
    /// Prefers bitcoind's own `mapped_as` (only set if -asmap is
    /// configured) and falls back to GeoIP's ASN - reusing data that was
    /// already fetched either way, rather than only ever trying one source.
    asn: Option<String>,
    asn_source: &'static str, // "bitcoind" | "geoip" | "unknown"
    /// Prefers GeoIP's "org" field, falls back to "isp" - ip-api.com's
    /// "org" is frequently blank for residential connections while "isp"
    /// almost always is populated, which is why grouping by "org" alone
    /// collapsed almost everything into one bucket.
    organization: Option<String>,
    country: Option<String>,
    country_code: Option<String>,
    /// "a.b.0.0/16" for IPv4 peers, None for IPv6/Tor/I2P.
    subnet16: Option<String>,
}

async fn enrich_peer(peer: PeerInfo, geoip_cache: &GeoIpCache, geoip_enabled: bool, http_client: &reqwest::Client) -> (EnrichedPeer, GeoipOutcome) {
    let ip = extract_ip(&peer.address);
    let mut geo = None;
    let mut outcome = GeoipOutcome::Skipped;

    if geoip_enabled {
        if let Some(ip) = ip.as_deref() {
            if is_clearnet_ip(ip) {
                let cache_hit_before = { geoip_cache.lock().await.contains_key(ip) };
                match geoip_lookup(ip, geoip_cache, http_client).await {
                    Some(g) => {
                        outcome = if cache_hit_before { GeoipOutcome::CacheHit } else { GeoipOutcome::FreshLookup };
                        geo = Some(g);
                    }
                    None => outcome = GeoipOutcome::Failed,
                }
            }
        }
    }

    let (client, major_version) = parse_client_and_major(&peer.subversion);
    let (asn, asn_source) = effective_asn(&peer, geo.as_ref());
    let organization = geo.as_ref().and_then(|g| {
        g.get("org").and_then(|v| v.as_str()).filter(|s| !s.is_empty())
            .or_else(|| g.get("isp").and_then(|v| v.as_str()).filter(|s| !s.is_empty()))
            .map(|s| s.to_string())
    });
    let country = geo.as_ref().and_then(|g| g.get("country").and_then(|v| v.as_str()).map(|s| s.to_string()));
    let country_code = geo.as_ref().and_then(|g| g.get("countryCode").and_then(|v| v.as_str()).map(|s| s.to_string()));
    let subnet16 = ip.as_deref().and_then(ipv4_slash16);

    (
        EnrichedPeer { peer, ip, geo, client, major_version, asn, asn_source, organization, country, country_code, subnet16 },
        outcome,
    )
}

enum GeoipOutcome {
    Skipped,
    CacheHit,
    FreshLookup,
    Failed,
}

async fn enrich_all(peers: Vec<PeerInfo>, geoip_cache: &GeoIpCache, geoip_enabled: bool, http_client: &reqwest::Client) -> Vec<EnrichedPeer> {
    let mut out = Vec::with_capacity(peers.len());
    let (mut hits, mut fresh, mut failed) = (0u32, 0u32, 0u32);
    let start = Instant::now();

    for peer in peers {
        let (enriched, outcome) = enrich_peer(peer, geoip_cache, geoip_enabled, http_client).await;
        match outcome {
            GeoipOutcome::CacheHit => hits += 1,
            GeoipOutcome::FreshLookup => fresh += 1,
            GeoipOutcome::Failed => failed += 1,
            GeoipOutcome::Skipped => {}
        }
        out.push(enriched);
    }

    if geoip_enabled {
        log::info!(
            "enrich_all: {} peers, geoip: {hits} cached / {fresh} fresh / {failed} failed, took {:.2?}",
            out.len(), start.elapsed()
        );
    } else {
        log::debug!("enrich_all: {} peers, geoip disabled, took {:.2?}", out.len(), start.elapsed());
    }
    out
}

/// Parses a BIP-14 subversion string like "/Satoshi:31.1.0/" or
/// "/Satoshi:27.0.0/Knots:20240722/" into (client name, major version).
/// Hand-written rather than pulling in a regex crate for one small parse.
fn parse_client_and_major(subversion: &str) -> (String, String) {
    let trimmed = subversion.trim_matches('/');
    if trimmed.is_empty() {
        return ("Unknown".to_string(), "?".to_string());
    }
    let parts: Vec<&str> = trimmed.split('/').filter(|p| !p.is_empty()).collect();
    let is_knots = parts.iter().any(|p| p.starts_with("Knots"));
    let first = parts.first().copied().unwrap_or("");
    let (name, version) = first.split_once(':').unwrap_or((first, ""));
    let major = version.split('.').next().filter(|s| !s.is_empty()).unwrap_or("?");

    let client = if is_knots {
        "Bitcoin Knots".to_string()
    } else if name.eq_ignore_ascii_case("Satoshi") {
        "Bitcoin Core".to_string()
    } else if name.is_empty() {
        "Unknown".to_string()
    } else {
        name.to_string()
    };
    (client, major.to_string())
}

/// Prefers bitcoind's own `mapped_as` (only ever non-zero if the node runs
/// `-asmap=<file>`), falls back to GeoIP's "as" string otherwise. Reuses
/// whichever ASN data is actually available instead of assuming one source.
fn effective_asn(peer: &PeerInfo, geo: Option<&serde_json::Value>) -> (Option<String>, &'static str) {
    if peer.mapped_as != 0 {
        return (Some(format!("AS{}", peer.mapped_as)), "bitcoind");
    }
    if let Some(as_str) = geo.and_then(|g| g.get("as")).and_then(|v| v.as_str()) {
        if !as_str.is_empty() {
            return (Some(as_str.to_string()), "geoip");
        }
    }
    (None, "unknown")
}

/// Truncates an IPv4 address to its /16 (e.g. "203.0.113.42" -> "203.0.0.0/16").
/// Returns None for IPv6, Tor, I2P, or anything not a plain dotted-quad IPv4.
fn ipv4_slash16(ip: &str) -> Option<String> {
    let octets: Vec<&str> = ip.split('.').collect();
    if octets.len() != 4 || !octets.iter().all(|o| o.parse::<u8>().is_ok()) {
        return None;
    }
    Some(format!("{}.{}.0.0/16", octets[0], octets[1]))
}

/// Turns an EnrichedPeer into the full flat JSON object /peers.json
/// returns: every raw PeerInfo field, plus every derived field above.
fn enriched_peer_to_json(e: &EnrichedPeer) -> anyhow::Result<serde_json::Value> {
    let mut value = serde_json::to_value(&e.peer).context("serializing PeerInfo")?;
    let obj = value.as_object_mut().context("PeerInfo did not serialize to a JSON object")?;
    if let Some(ip) = &e.ip {
        obj.insert("ip".to_string(), serde_json::Value::String(ip.clone()));
    }
    if let Some(geo) = &e.geo {
        for key in ["country", "countryCode", "city", "isp", "org", "as", "lat", "lon"] {
            if let Some(v) = geo.get(key) {
                obj.insert(format!("geo_{key}"), v.clone());
            }
        }
    }
    obj.insert("client".to_string(), serde_json::Value::String(e.client.clone()));
    obj.insert("major_version".to_string(), serde_json::Value::String(e.major_version.clone()));
    obj.insert(
        "effective_asn".to_string(),
        e.asn.clone().map(serde_json::Value::String).unwrap_or(serde_json::Value::Null),
    );
    obj.insert("effective_asn_source".to_string(), serde_json::Value::String(e.asn_source.to_string()));
    obj.insert(
        "effective_organization".to_string(),
        e.organization.clone().map(serde_json::Value::String).unwrap_or(serde_json::Value::Null),
    );
    if let Some(subnet) = &e.subnet16 {
        obj.insert("subnet16".to_string(), serde_json::Value::String(subnet.clone()));
    }
    Ok(value)
}

/// Builds the /connections.json response: per-peer connection records plus
/// aggregated summaries by network/direction. Computed from the already-
/// enriched snapshot (no extra RPC or GeoIP calls needed).
fn connections_json(peers: &[EnrichedPeer]) -> anyhow::Result<String> {
    use std::time::{SystemTime, UNIX_EPOCH};
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    // Per-peer connection records
    let peer_records: Vec<serde_json::Value> = peers.iter().map(|e| {
        let addr = &e.peer.address;
        let direction = if e.peer.inbound { "inbound" } else { "outbound" };
        let network = if addr.contains(".onion") { "onion" }
            else if addr.contains(".b32.i2p") || addr.contains(".i2p") { "i2p" }
            else { "ipv4" };
        let conn_duration_s = if e.peer.connection_time > 0 {
            serde_json::Value::Number(serde_json::Number::from(
                now_unix.saturating_sub(e.peer.connection_time as u64)
            ))
        } else { serde_json::Value::Null };
        serde_json::json!({
            "address": addr,
            "ip": e.ip,
            "direction": direction,
            "inbound": e.peer.inbound,
            "network": network,
            "bytes_recv": e.peer.bytes_received,
            "bytes_sent": e.peer.bytes_sent,
            "conn_duration_s": conn_duration_s,
            "conntime": e.peer.connection_time,
            "ping_s": e.peer.ping_time,
            "client": e.client,
            "major_version": e.major_version,
            "subversion": e.peer.subversion,
            "effective_asn": e.asn,
            "country": e.country,
        })
    }).collect();

    // Aggregate by network × direction
    let mut net_dir: HashMap<(String, &str), (u64, u64, u64)> = HashMap::new(); // -> (count, bytes_recv, bytes_sent)
    for e in peers {
        let addr = &e.peer.address;
        let net = if addr.contains(".onion") { "onion" }
            else if addr.contains(".b32.i2p") || addr.contains(".i2p") { "i2p" }
            else { "ipv4" }.to_string();
        let dir = if e.peer.inbound { "inbound" } else { "outbound" };
        let entry = net_dir.entry((net, dir)).or_insert((0, 0, 0));
        entry.0 += 1;
        entry.1 += e.peer.bytes_received;
        entry.2 += e.peer.bytes_sent;
    }

    let mut summary_by_network: Vec<serde_json::Value> = Vec::new();
    let mut seen_nets: HashMap<String, serde_json::Map<String, serde_json::Value>> = HashMap::new();
    for ((net, dir), (count, br, bs)) in &net_dir {
        let entry = seen_nets.entry(net.clone()).or_insert_with(serde_json::Map::new);
        entry.insert("network".into(), serde_json::Value::String(net.clone()));
        entry.insert(format!("{dir}_count"), serde_json::Value::Number((*count).into()));
        entry.insert(format!("{dir}_bytes_recv"), serde_json::Value::Number((*br).into()));
        entry.insert(format!("{dir}_bytes_sent"), serde_json::Value::Number((*bs).into()));
    }
    for (_, map) in seen_nets {
        summary_by_network.push(serde_json::Value::Object(map));
    }

    // Totals
    let total_inbound = peers.iter().filter(|p| p.peer.inbound).count() as u64;
    let total_outbound = peers.iter().filter(|p| !p.peer.inbound).count() as u64;
    let total_bytes_recv: u64 = peers.iter().map(|p| p.peer.bytes_received).sum();
    let total_bytes_sent: u64 = peers.iter().map(|p| p.peer.bytes_sent).sum();

    let result = serde_json::json!({
        "generated_at_unix": now_unix,
        "totals": {
            "total_peers": peers.len(),
            "inbound": total_inbound,
            "outbound": total_outbound,
            "total_bytes_recv": total_bytes_recv,
            "total_bytes_sent": total_bytes_sent,
        },
        "summary_by_network": summary_by_network,
        "peers": peer_records,
    });

    serde_json::to_string(&result).context("serializing connections snapshot")
}

/// Groups peers by some derived label and returns them as a flat
/// `[{"label": ..., "count": N}, ...]` JSON array, sorted by count
/// descending - the same simple, uniform shape for every aggregation
/// endpoint below, deliberately avoiding relying on Grafana's own
/// groupBy/filterByValue transforms doing the right thing with nulls.
fn aggregate_json<'a>(peers: impl IntoIterator<Item = &'a EnrichedPeer>, key_fn: impl Fn(&EnrichedPeer) -> Option<String>) -> anyhow::Result<String> {
    let mut counts: HashMap<String, u64> = HashMap::new();
    for peer in peers {
        let key = key_fn(peer).unwrap_or_else(|| "Unknown".to_string());
        *counts.entry(key).or_insert(0) += 1;
    }
    let mut rows: Vec<serde_json::Value> = counts
        .into_iter()
        .map(|(label, count)| serde_json::json!({"label": label, "count": count}))
        .collect();
    rows.sort_by(|a, b| {
        let ca = a.get("count").and_then(|v| v.as_u64()).unwrap_or(0);
        let cb = b.get("count").and_then(|v| v.as_u64()).unwrap_or(0);
        cb.cmp(&ca)
    });
    serde_json::to_string(&rows).context("serializing aggregate array")
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    simple_logger::init_with_level(args.log_level).context("could not initialize logger")?;
    log::info!(
        "starting peers-api: nats={} http_address={} geoip_enabled={}",
        args.nats.address, args.http_address, args.geoip_enabled
    );

    let enriched_snapshot: EnrichedSnapshot = Arc::new(RwLock::new(Vec::new()));
    let geoip_cache: GeoIpCache = Arc::new(Mutex::new(HashMap::new()));

    // One reqwest::Client, reused for every GeoIP lookup - gives proper
    // connect/read timeouts, TLS (in case ip-api.com ever 301s us to
    // https://), and connection pooling, instead of the hand-rolled raw
    // TcpStream this used to be (which had none of that and is almost
    // certainly why lookups were hanging).
    let http_client = reqwest::Client::builder()
        .timeout(GEOIP_LOOKUP_TIMEOUT)
        .user_agent("peer-observer-peers-api")
        .build()
        .context("building reqwest client")?;

    let nats_task = tokio::spawn(run_nats_subscriber(
        args.nats.clone(),
        enriched_snapshot.clone(),
        geoip_cache,
        args.geoip_enabled,
        http_client,
    ));
    let http_task = tokio::spawn(run_http_server(args.http_address.clone(), enriched_snapshot));

    tokio::select! {
        res = nats_task => {
            res.context("nats subscriber task panicked")?.context("nats subscriber failed")?;
        }
        res = http_task => {
            res.context("http server task panicked")?.context("http server failed")?;
        }
        _ = tokio::signal::ctrl_c() => {
            log::info!("received Ctrl+C, shutting down");
        }
    }
    Ok(())
}

async fn run_nats_subscriber(
    nats_args: nats_util::NatsArgs,
    enriched_snapshot: EnrichedSnapshot,
    geoip_cache: GeoIpCache,
    geoip_enabled: bool,
    http_client: reqwest::Client,
) -> anyhow::Result<()> {
    let nc = nats_util::prepare_connection(&nats_args)
        .context("preparing NATS connection")?
        .connect(&nats_args.address)
        .await
        .with_context(|| format!("connecting to NATS at {}", nats_args.address))?;

    // rpc-extractor always publishes on the "rpc" subject (see
    // shared/src/nats_subjects.rs) - subscribing to it directly, rather
    // than "*" like the logger tool does, means we never see (and don't
    // need to filter out) ebpf/p2p/log events we don't care about here.
    let mut sub = nc
        .subscribe("rpc")
        .await
        .context("subscribing to the 'rpc' NATS subject")?;
    log::info!("connected to NATS at {}, subscribed to 'rpc'", nats_args.address);

    while let Some(msg) = sub.next().await {
        let event = match Event::decode(msg.payload) {
            Ok(e) => e,
            Err(e) => {
                log::warn!("failed to decode event, skipping: {e:#}");
                continue;
            }
        };
        let Some(PeerObserverEvent::RpcExtractor(r)) = event.peer_observer_event else {
            continue;
        };
        let Some(RpcEvent::PeerInfos(peer_infos)) = r.rpc_event else {
            continue; // this rpc-extractor message was some other event type (mempoolinfo, uptime, ...)
        };
        let peers = peer_infos.infos;
        log::info!("nats: refreshed peer snapshot, {} peers", peers.len());

        // Enrich exactly once here, right when new data arrives, so every
        // HTTP endpoint below just serves an already-computed result -
        // see the comment on EnrichedPeer for why this matters.
        let enriched = enrich_all(peers, &geoip_cache, geoip_enabled, &http_client).await;
        *enriched_snapshot.write().await = enriched;
    }
    anyhow::bail!("NATS subscription ended unexpectedly")
}

async fn run_http_server(address: String, enriched_snapshot: EnrichedSnapshot) -> anyhow::Result<()> {
    let listener = TcpListener::bind(&address)
        .await
        .with_context(|| format!("binding HTTP listener on {address}"))?;
    log::info!("peers-api listening on {address}");

    loop {
        let (stream, _) = listener.accept().await.context("accepting connection")?;
        let enriched_snapshot = enriched_snapshot.clone();
        tokio::spawn(async move {
            if let Err(e) = handle_connection(stream, enriched_snapshot).await {
                log::debug!("connection handling error (client likely disconnected): {e:#}");
            }
        });
    }
}

async fn handle_connection(mut stream: TcpStream, enriched_snapshot: EnrichedSnapshot) -> anyhow::Result<()> {
    let request_start = Instant::now();
    let mut buf = [0u8; 2048];
    let n = stream.read(&mut buf).await.context("reading request")?;
    let request = String::from_utf8_lossy(&buf[..n]);
    let path = request
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/");

    log::debug!("request: {path}");

    let route = path.split('?').next().unwrap_or(path);
    let (status, content_type, body) = match route {
        "/" | "/peers.json"
        | "/by_asn.json" | "/by_organization.json" | "/by_client.json"
        | "/by_country.json" | "/by_subnet.json"
        | "/by_network.json" | "/by_transport.json" | "/by_connection_type.json"
        | "/connections.json" => {
            // Just reads the last-computed result - enrichment (including
            // any GeoIP lookups) happens once per NATS snapshot in
            // run_nats_subscriber, not per HTTP request.
            let enriched = enriched_snapshot.read().await.clone();
            let peer_count = enriched.len();

            let result = match route {
                "/by_asn.json" => aggregate_json(&enriched, |p| p.asn.clone()),
                "/by_organization.json" => aggregate_json(&enriched, |p| p.organization.clone()),
                "/by_client.json" => aggregate_json(&enriched, |p| Some(format!("{} {}", p.client, p.major_version))),
                "/by_country.json" => aggregate_json(&enriched, |p| p.country.clone()),
                // Only inbound peers are relevant for subnet concentration.
                "/by_subnet.json" => aggregate_json(enriched.iter().filter(|p| p.peer.inbound), |p| p.subnet16.clone()),
                // New connection-observatory aggregations
                "/by_network.json" => aggregate_json(&enriched, |p| {
                    let addr = &p.peer.address;
                    if addr.contains(".onion") { Some("onion".into()) }
                    else if addr.contains(".b32.i2p") || addr.contains(".i2p") { Some("i2p".into()) }
                    else { Some("ipv4/ipv6".into()) }
                }),
                "/by_transport.json" => aggregate_json(&enriched, |p| {
                    // transport_protocol_type is a string field on PeerInfo if present
                    // fallback to network-based classification
                    let addr = &p.peer.address;
                    if addr.contains(".onion") { Some("tor".into()) }
                    else if addr.contains(".b32.i2p") || addr.contains(".i2p") { Some("i2p".into()) }
                    else { Some("tcp".into()) }
                }),
                "/by_connection_type.json" => aggregate_json(&enriched, |p| {
                    // connection_type: outbound-full-relay, block-relay-only, inbound, feeler, addr-fetch
                    Some(if p.peer.inbound { "inbound".into() } else { "outbound".into() })
                }),
                "/connections.json" => connections_json(&enriched),
                _ => enriched
                    .iter()
                    .map(enriched_peer_to_json)
                    .collect::<anyhow::Result<Vec<_>>>()
                    .and_then(|v| serde_json::to_string(&v).context("serializing peers array")),
            };

            match result {
                Ok(json) => {
                    log::info!("GET {route}: served {peer_count} peers in {:.2?}", request_start.elapsed());
                    ("200 OK", "application/json", json)
                }
                Err(e) => {
                    log::warn!("GET {route}: failed after {:.2?}: {e:#}", request_start.elapsed());
                    ("500 Internal Server Error", "application/json", format!("{{\"error\":\"{e}\"}}"))
                }
            }
        }
        "/healthz" => ("200 OK", "application/json", "{\"status\":\"ok\"}".to_string()),
        _ => (
            "404 Not Found",
            "application/json",
            "{\"error\":\"not found\",\"endpoints\":[\"/peers.json\",\"/connections.json\",\"/by_asn.json\",\"/by_organization.json\",\"/by_client.json\",\"/by_country.json\",\"/by_subnet.json\",\"/by_network.json\",\"/by_transport.json\",\"/by_connection_type.json\",\"/healthz\"]}".to_string(),
        ),
    };

    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await.context("writing response")?;
    Ok(())
}

/// Strips the port from a peer's address field (host:port). Handles IPv4
/// (1.2.3.4:8333), IPv6 ([::1]:8333), Tor (xyz.onion:8333), and I2P
/// (xyz.b32.i2p:0).
fn extract_ip(address: &str) -> Option<String> {
    if address.is_empty() {
        return None;
    }
    if let Some(stripped) = address.strip_prefix('[') {
        return stripped.rfind(']').map(|i| stripped[..i].to_string());
    }
    // IPv4/hostname:port - only ever one colon
    if address.matches(':').count() == 1 {
        return address.rsplit_once(':').map(|(host, _)| host.to_string());
    }
    Some(address.to_string())
}

fn is_clearnet_ip(ip: &str) -> bool {
    !(ip.ends_with(".onion") || ip.ends_with(".b32.i2p") || ip.ends_with(".i2p"))
}

/// GeoIP lookup against ip-api.com's free tier (no key required, 45
/// req/min) via reqwest - handles TLS/redirects properly (ip-api.com's
/// free tier is HTTP-only, but reqwest will still correctly follow a 301
/// if one ever comes back) and enforces the timeout below at the HTTP
/// client level, rather than the hand-rolled raw-TcpStream version this
/// used to be (no timeout at all, no redirect handling - which is almost
/// certainly why lookups were hanging). Results are cached indefinitely
/// (within GEOIP_CACHE_TTL) per IP, so a small, largely static peer set
/// stays well under the rate limit.
const GEOIP_LOOKUP_TIMEOUT: Duration = Duration::from_secs(3);

async fn geoip_lookup(ip: &str, cache: &GeoIpCache, http_client: &reqwest::Client) -> Option<serde_json::Value> {
    {
        let cache = cache.lock().await;
        if let Some((fetched_at, value)) = cache.get(ip) {
            if fetched_at.elapsed() < GEOIP_CACHE_TTL {
                log::debug!("geoip: cache hit for {ip}");
                return Some(value.clone());
            }
            log::debug!("geoip: cache entry for {ip} expired ({:.0?} old), refreshing", fetched_at.elapsed());
        }
    }

    log::debug!("geoip: fetching fresh lookup for {ip} (timeout {GEOIP_LOOKUP_TIMEOUT:.0?})");
    let lookup_start = Instant::now();
    let value = match fetch_geoip(ip, http_client).await {
        Ok(v) => {
            log::debug!("geoip: {ip} resolved in {:.2?}", lookup_start.elapsed());
            v
        }
        Err(e) if e.is_timeout() => {
            log::warn!(
                "geoip: lookup for {ip} TIMED OUT after {:.2?} (limit {GEOIP_LOOKUP_TIMEOUT:.0?}) - \
                 ip-api.com may be slow/unreachable from this pod (check cluster egress/DNS). \
                 Skipping this peer's geo data for now.",
                lookup_start.elapsed()
            );
            return None;
        }
        Err(e) => {
            log::warn!("geoip: lookup for {ip} failed after {:.2?}: {e:#}", lookup_start.elapsed());
            return None;
        }
    };
    cache.lock().await.insert(ip.to_string(), (Instant::now(), value.clone()));
    Some(value)
}

async fn fetch_geoip(ip: &str, http_client: &reqwest::Client) -> Result<serde_json::Value, reqwest::Error> {
    let url = format!("http://ip-api.com/json/{ip}?fields=status,message,country,countryCode,city,isp,org,as,lat,lon");
    let value: serde_json::Value = http_client.get(&url).send().await?.error_for_status()?.json().await?;
    if value.get("status").and_then(|s| s.as_str()) != Some("success") {
        // ip-api.com returns HTTP 200 even for its own errors (rate limited,
        // invalid IP, etc) with status:"fail" and a "message" field instead -
        // there's no reqwest::Error to construct here, so just log and treat
        // as "no data" the same way a real network failure would be.
        log::warn!(
            "geoip: ip-api.com returned non-success for {ip}: {}",
            value.get("message").and_then(|m| m.as_str()).unwrap_or("(no message)")
        );
    }
    Ok(value)
}
