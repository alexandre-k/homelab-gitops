#!/usr/bin/env python3
"""
peers-api - tiny HTTP service exposing bitcoind's full `getpeerinfo` RPC
response as JSON (every field bitcoind gives: address, subver, connection
type, ASN via -asmap if configured, ping times, bytes sent/recv, inbound/
outbound, permissions, etc), optionally enriched with a GeoIP country/city
lookup per peer.

Why this exists, and why it's separate from the Prometheus metrics: a
Prometheus time series per connected peer (keyed by IP) is exactly the
high-cardinality anti-pattern Prometheus warns against - peer sets churn
constantly, and each IP that has ever connected becomes a distinct label
value forever accumulating in the TSDB. This service instead serves the
current snapshot as plain JSON, meant to be rendered as a live table in
Grafana via the Infinity/JSON API datasource (which is not itself a
metrics store, so there's no cardinality cost) - see README.md.

Endpoints:
  GET /peers.json           – full enriched peer list
  GET /by_asn.json          – aggregate: {label, count} by ASN
  GET /by_organization.json – aggregate: {label, count} by org
  GET /by_client.json       – aggregate: {label, count} by client+version
  GET /by_country.json      – aggregate: {label, count} by country
  GET /by_subnet.json       – aggregate: {label, count} by /16 (inbound only)
  GET /connections.json     – connection observatory: per-peer transport
                              breakdown with bytes, duration, protocol type,
                              plus aggregated summaries by network/direction
  GET /healthz              – health check

No external dependencies - stdlib only.
"""
import json
import os
import time
import datetime
import urllib.request
import urllib.error
from collections import defaultdict
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

RPC_URL = os.environ["BITCOIND_RPC_URL"]
RPC_USER = os.environ["BITCOIND_RPC_USER"]
RPC_PASSWORD = os.environ["BITCOIND_RPC_PASSWORD"]
LISTEN_PORT = int(os.environ.get("LISTEN_PORT", "8080"))
GEOIP_ENABLED = os.environ.get("GEOIP_ENABLED", "false").lower() == "true"
GEOIP_URL_TEMPLATE = os.environ.get(
    "GEOIP_URL_TEMPLATE",
    "http://ip-api.com/json/{ip}?fields=status,country,countryCode,city,isp,org,as,lat,lon",
)
GEOIP_CACHE_TTL_SECONDS = int(os.environ.get("GEOIP_CACHE_TTL_SECONDS", str(24 * 3600)))

_geoip_cache = {}  # ip -> (fetched_at, data)


def rpc_call(method, params=None):
    body = json.dumps({"jsonrpc": "1.0", "id": "peers-api", "method": method, "params": params or []}).encode()
    req = urllib.request.Request(RPC_URL, data=body, headers={"Content-Type": "application/json"})
    import base64
    auth = base64.b64encode(f"{RPC_USER}:{RPC_PASSWORD}".encode()).decode()
    req.add_header("Authorization", f"Basic {auth}")
    with urllib.request.urlopen(req, timeout=10) as resp:
        result = json.load(resp)
    if result.get("error"):
        raise RuntimeError(f"RPC error: {result['error']}")
    return result["result"]


def extract_ip(addr):
    """Strip the port from a peer's addr field. Handles IPv4 (1.2.3.4:8333),
    IPv6 ([::1]:8333), Tor (xyz.onion:8333), and I2P (xyz.b32.i2p:0)."""
    if not addr:
        return None
    if addr.startswith("["):
        return addr[1:addr.rfind("]")]
    if addr.count(":") == 1:
        return addr.rsplit(":", 1)[0]
    return addr.rsplit(":", 1)[0] if addr.count(":") > 1 and "." in addr else addr


def is_clearnet_ip(ip):
    if not ip:
        return False
    if ip.endswith(".onion") or ip.endswith(".b32.i2p") or ip.endswith(".i2p"):
        return False
    return True


def classify_network(peer):
    """Classify the transport network for a peer.

    Returns one of: 'clearnet_tcp', 'tor', 'i2p', 'cjdns', 'unknown'.
    Combines bitcoind's 'network' field (most reliable, set since Core 21)
    with addr-based heuristics for older nodes.
    """
    network = peer.get("network", "")
    if network:
        return network  # bitcoind's own classification: ipv4, ipv6, onion, i2p, cjdns
    addr = peer.get("addr", "")
    if ".onion" in addr:
        return "onion"
    if ".b32.i2p" in addr or ".i2p" in addr:
        return "i2p"
    return "ipv4"  # best guess for clearnet


def connection_duration_seconds(conntime):
    """Return how long (seconds) the peer has been connected."""
    if not conntime:
        return None
    return int(time.time()) - int(conntime)


def geoip_lookup(ip):
    now = time.time()
    cached = _geoip_cache.get(ip)
    if cached and (now - cached[0]) < GEOIP_CACHE_TTL_SECONDS:
        return cached[1]
    try:
        url = GEOIP_URL_TEMPLATE.format(ip=ip)
        with urllib.request.urlopen(url, timeout=3) as resp:
            data = json.load(resp)
        if data.get("status") != "success":
            data = {"error": data.get("message", "lookup failed")}
    except Exception as e:  # noqa: BLE001
        data = {"error": str(e)}
    _geoip_cache[ip] = (now, data)
    return data


def build_peers_snapshot():
    peers = rpc_call("getpeerinfo")
    out = []
    for p in peers:
        entry = dict(p)
        ip = extract_ip(p.get("addr"))
        entry["ip"] = ip
        entry["network_type"] = classify_network(p)
        entry["conn_duration_s"] = connection_duration_seconds(p.get("conntime"))
        if GEOIP_ENABLED and ip and is_clearnet_ip(ip):
            geo = geoip_lookup(ip)
            entry["geo_country"] = geo.get("country")
            entry["geo_country_code"] = geo.get("countryCode")
            entry["geo_city"] = geo.get("city")
            entry["geo_isp"] = geo.get("isp")
            entry["geo_org"] = geo.get("org")
            entry["geo_as"] = geo.get("as")
            entry["geo_lat"] = geo.get("lat")
            entry["geo_lon"] = geo.get("lon")
            if "error" in geo:
                entry["geo_error"] = geo["error"]
        out.append(entry)
    return out


def build_connections_snapshot(peers_snapshot=None):
    """Build the /connections.json response.

    Returns a dict with:
      - 'peers': list of per-peer connection records (address, direction,
        network_type, transport_protocol_type, bytes_recv, bytes_sent,
        conn_duration_s, ping_s, connection_type, subversion)
      - 'summary_by_network': [{network, inbound_count, outbound_count,
        total_bytes_recv, total_bytes_sent}]
      - 'summary_by_direction': [{direction, count, total_bytes_recv,
        total_bytes_sent, avg_ping_s}]
      - 'totals': {total_peers, inbound, outbound, total_bytes_recv,
        total_bytes_sent, networks: {...}}
    """
    if peers_snapshot is None:
        peers_snapshot = build_peers_snapshot()

    per_peer = []
    for p in peers_snapshot:
        direction = "inbound" if p.get("inbound") else "outbound"
        per_peer.append({
            "address": p.get("addr", ""),
            "ip": p.get("ip"),
            "direction": direction,
            "inbound": p.get("inbound", False),
            "network": p.get("network", p.get("network_type", "unknown")),
            "network_type": p.get("network_type", "unknown"),
            "transport_protocol_type": p.get("transport_protocol_type", ""),
            "connection_type": p.get("connection_type", ""),
            "bytes_recv": p.get("bytesrecv", 0),
            "bytes_sent": p.get("bytessent", 0),
            "conn_duration_s": p.get("conn_duration_s"),
            "conntime": p.get("conntime"),
            "ping_s": p.get("pingtime"),
            "ping_wait_s": p.get("pingwait"),
            "subversion": p.get("subversion", ""),
            "client": p.get("client", ""),
            "timeoffset": p.get("timeoffset", 0),
            "addr_rate_limited": p.get("addr_rate_limited", False),
            "effective_asn": p.get("effective_asn"),
            "geo_country": p.get("geo_country"),
        })

    # Aggregate by network
    net_stats = defaultdict(lambda: {"inbound_count": 0, "outbound_count": 0,
                                      "total_bytes_recv": 0, "total_bytes_sent": 0})
    dir_stats = defaultdict(lambda: {"count": 0, "total_bytes_recv": 0,
                                      "total_bytes_sent": 0, "ping_sum": 0.0, "ping_n": 0})
    totals = {"total_peers": 0, "inbound": 0, "outbound": 0,
              "total_bytes_recv": 0, "total_bytes_sent": 0, "networks": {}}

    for p in per_peer:
        net = p["network"] or "unknown"
        d = p["direction"]
        br, bs = p["bytes_recv"] or 0, p["bytes_sent"] or 0

        if d == "inbound":
            net_stats[net]["inbound_count"] += 1
            dir_stats["inbound"]["count"] += 1
        else:
            net_stats[net]["outbound_count"] += 1
            dir_stats["outbound"]["count"] += 1

        net_stats[net]["total_bytes_recv"] += br
        net_stats[net]["total_bytes_sent"] += bs
        dir_stats[d]["total_bytes_recv"] += br
        dir_stats[d]["total_bytes_sent"] += bs
        if p["ping_s"] is not None:
            dir_stats[d]["ping_sum"] += p["ping_s"]
            dir_stats[d]["ping_n"] += 1

        totals["total_peers"] += 1
        totals["total_bytes_recv"] += br
        totals["total_bytes_sent"] += bs
        totals["networks"][net] = totals["networks"].get(net, 0) + 1

    if d := dir_stats.get("inbound"):
        totals["inbound"] = d["count"]
    if d := dir_stats.get("outbound"):
        totals["outbound"] = d["count"]

    summary_by_network = sorted(
        [{"network": k, **v} for k, v in net_stats.items()],
        key=lambda x: -(x["inbound_count"] + x["outbound_count"])
    )
    summary_by_direction = []
    for direction, stats in dir_stats.items():
        avg_ping = (stats["ping_sum"] / stats["ping_n"]) if stats["ping_n"] > 0 else None
        summary_by_direction.append({
            "direction": direction,
            "count": stats["count"],
            "total_bytes_recv": stats["total_bytes_recv"],
            "total_bytes_sent": stats["total_bytes_sent"],
            "avg_ping_s": round(avg_ping, 4) if avg_ping is not None else None,
        })

    return {
        "generated_at": datetime.datetime.utcnow().isoformat() + "Z",
        "peers": per_peer,
        "summary_by_network": summary_by_network,
        "summary_by_direction": sorted(summary_by_direction, key=lambda x: x["direction"]),
        "totals": totals,
    }


class Handler(BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):
        pass  # keep container logs quiet

    def _json(self, code, payload):
        if isinstance(payload, (dict, list)):
            body = json.dumps(payload).encode()
        else:
            body = payload if isinstance(payload, bytes) else payload.encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Access-Control-Allow-Origin", "*")
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        path = self.path.split("?")[0]

        if path.startswith("/healthz"):
            self._json(200, {"status": "ok"})
            return

        if path in ("/", "/peers.json"):
            try:
                self._json(200, build_peers_snapshot())
            except Exception as e:
                self._json(502, {"error": str(e)})
            return

        if path == "/connections.json":
            try:
                # Build peer snapshot once, reuse for connections summary
                peers = build_peers_snapshot()
                self._json(200, build_connections_snapshot(peers))
            except Exception as e:
                self._json(502, {"error": str(e)})
            return

        # Aggregate endpoints
        aggregate_routes = {
            "/by_asn.json": lambda p: p.get("effective_asn") or p.get("geo_as"),
            "/by_organization.json": lambda p: p.get("effective_organization") or p.get("geo_org") or p.get("geo_isp"),
            "/by_client.json": lambda p: (p.get("client") or "Unknown"),
            "/by_country.json": lambda p: p.get("geo_country"),
            "/by_subnet.json": None,  # handled specially
            "/by_network.json": lambda p: p.get("network_type") or p.get("network"),
            "/by_transport.json": lambda p: p.get("transport_protocol_type") or "unknown",
            "/by_connection_type.json": lambda p: p.get("connection_type") or "unknown",
        }

        if path in aggregate_routes:
            try:
                peers = build_peers_snapshot()
                if path == "/by_subnet.json":
                    # Only inbound IPv4
                    from ipaddress import ip_address, IPv4Address
                    rows = defaultdict(int)
                    for p in peers:
                        if not p.get("inbound"):
                            continue
                        ip = p.get("ip")
                        if not ip:
                            continue
                        try:
                            if isinstance(ip_address(ip), IPv4Address):
                                parts = ip.split(".")
                                rows[f"{parts[0]}.{parts[1]}.0.0/16"] += 1
                        except ValueError:
                            pass
                    result = sorted(
                        [{"label": k, "count": v} for k, v in rows.items()],
                        key=lambda x: -x["count"]
                    )
                else:
                    key_fn = aggregate_routes[path]
                    rows = defaultdict(int)
                    for p in peers:
                        rows[key_fn(p) or "Unknown"] += 1
                    result = sorted(
                        [{"label": k, "count": v} for k, v in rows.items()],
                        key=lambda x: -x["count"]
                    )
                self._json(200, result)
            except Exception as e:
                self._json(502, {"error": str(e)})
            return

        self._json(404, {
            "error": "not found",
            "endpoints": [
                "/peers.json", "/connections.json",
                "/by_asn.json", "/by_organization.json", "/by_client.json",
                "/by_country.json", "/by_subnet.json",
                "/by_network.json", "/by_transport.json", "/by_connection_type.json",
                "/healthz"
            ]
        })


if __name__ == "__main__":
    server = ThreadingHTTPServer(("0.0.0.0", LISTEN_PORT), Handler)
    print(f"peers-api listening on :{LISTEN_PORT} (geoip={'on' if GEOIP_ENABLED else 'off'})", flush=True)
    server.serve_forever()
