# peer-observer (Helm chart)

Runs [peer-observer](https://github.com/peer-observer/peer-observer)'s
`rpc-extractor`, `ebpf-extractor`, `p2p-extractor`, `log-extractor`, and
`metrics` tool against your existing bitcoind, wired through a NATS bus,
exposing Prometheus metrics and a Grafana dashboard.

## Scope - what's included and why

peer-observer has five possible extractors. This chart deploys four:

- **rpc-extractor** - works against any plain bitcoind over RPC, no
  changes needed to your `bitcoind` release.
- **ebpf-extractor** - runs as its own privileged, `hostPID: true` pod
  pinned to the same node as `bitcoind`, and attaches to `bitcoind`'s
  process from *outside* its pod via `/proc/<pid>/root`. This works
  without any changes to your `bitcoind` release, but only because this is
  a single-node cluster - see "Exposing the eBPF, P2P, and log extractors"
  below for exactly how.
- **log-extractor** - mounts `bitcoind`'s own PVC read-only (same-node,
  same reasoning) to tail `debug.log`. Also no changes to your `bitcoind`
  release needed.
- **p2p-extractor** - needs `bitcoind` to open an *outbound* connection to
  it, which does require one line added to `bitcoin.conf`. This is the one
  piece that touches your `bitcoind` release - see below.

Not included:
- **ipc-extractor** is experimental and needs a `bitcoin-node` binary
  built with `-ipcbind`, not the standard `bitcoind` you're running.

## 1. Build the images

peer-observer publishes no container images (source-only Rust workspace),
so build your own. No registry needed - since this is a single-node
cluster, images built locally with `podman` can be imported straight into
k3s's containerd.

**The five Rust binaries** (from the peer-observer source, cloned separately):

```bash
git clone https://github.com/peer-observer/peer-observer.git
cp docker/Dockerfile peer-observer/Dockerfile
cp scripts/*.sh peer-observer/scripts/
cd peer-observer

for target in rpc-extractor metrics ebpf-extractor p2p-extractor log-extractor; do
  podman build --target "runtime-${target}" -t "localhost/peer-observer-${target}:local" .
done
```

**peers-api** (from *this chart's* directory - it's not part of the
upstream peer-observer source, no separate clone needed):

```bash
cd /path/to/this/peer-observer/chart
podman build -f peers-api/Dockerfile -t localhost/peer-observer-peers-api:local peers-api/
```

**Import all six into k3s's containerd** (no registry/push needed):

```bash
for image in rpc-extractor metrics ebpf-extractor p2p-extractor log-extractor peers-api; do
  podman save "localhost/peer-observer-${image}:local" -o "/tmp/${image}.tar"
  sudo k3s ctr images import "/tmp/${image}.tar"
  rm "/tmp/${image}.tar"
done
```

`values.yaml` is already set to `localhost/peer-observer-<component>:local`
for every component, matching these tags, with `imagePullPolicy:
IfNotPresent` - so once imported, Kubernetes won't try to pull them from
anywhere.

## 2. Set bitcoind RPC credentials

Your bitcoind Service (`bitcoind-bitcoind.bitcoind.svc.cluster.local:8332`)
is already set as `bitcoind.rpcHost`. Set `bitcoind.rpcUser` /
`bitcoind.rpcPassword` in `values.yaml` to a real RPC user configured on
that node (`rpcauth=` line in its `bitcoin.conf`), or set
`bitcoind.existingSecret` to a Secret you create yourself containing the
password.

If instead you can mount bitcoind's actual data directory here (e.g. it's
on a hostPath/PVC you also have access to), set `bitcoind.cookieFile.enabled: true`
and point `hostPath` at it to use cookie-auth instead.

## 3. Install

```bash
helm install peer-observer . -f values.yaml -n bitcoind
```

## 4. Verify data is flowing

```bash
kubectl port-forward -n bitcoind svc/peer-observer-peer-observer-metrics 8282:8282
curl localhost:8282/metrics | grep peerobserver_rpc_blockchaininfo_blocks
```

## 5. Prometheus & Grafana

- **Prometheus Operator (kube-prometheus-stack)**: set
  `prometheus.serviceMonitor.enabled: true` and
  `prometheus.serviceMonitor.labels` to whatever your Prometheus's
  `serviceMonitorSelector` expects (commonly `release: <prometheus-release-name>`).
- **Plain Prometheus**: both the `metrics` and `rpc-extractor` Services
  carry `prometheus.io/scrape`/`prometheus.io/port` annotations for
  annotation-based scrape configs.
- **Grafana**: if you run the `grafana/grafana` chart with
  `sidecar.dashboards.enabled: true`, the dashboard ConfigMap (labeled
  `grafana_dashboard: "1"` by default) is picked up automatically. Otherwise
  import `dashboards/bitcoind-rpc-overview.json` by hand.

## Exposing the eBPF, P2P, and log extractors

These three need real access into (or a connection from) the `bitcoind`
pod, which is a *separate* Helm release we don't control.

### ebpf-extractor - no changes needed to your bitcoind release

Since this is a single-node cluster, `ebpf-extractor` runs as its own
privileged pod with `hostPID: true`, pinned to the same node
(`bitcoindPod.nodeName: <your-node-name>`). With `hostPID`, its `/proc` shows every
process on the node - including `bitcoind`'s, under its host-level PID
(not the PID `bitcoind` sees for itself inside its own pod, usually `1`).
The image's entrypoint script (`scripts/ebpf-extractor-entrypoint.sh`)
finds that PID by matching `bitcoind` in `/proc/*/cmdline`, then reaches
the actual binary via the `/proc/<pid>/root/...` magic-link into its mount
namespace - readable because the pod is privileged.

Bitcoin Core `v31.1.0` (confirmed on your node) ships with USDT
tracepoints compiled into the release binary by default, so no bitcoind
rebuild is needed.

If `bitcoind` restarts, its host PID changes - the entrypoint script
detects the exited `ebpf-extractor` process and re-attaches automatically
within a few seconds.

### log-extractor - also no changes needed

Mounts the *same* PVC (`bitcoindPod.dataPVC: bitcoind-bitcoind-data`)
read-only, pinned to the same node - a `ReadWriteOnce` PVC can be mounted
by multiple pods as long as they're on the same node, which they are here.
`debug.log` is mode `600` owned by uid `100`/gid `101` inside that volume
(confirmed on your node), so `logExtractor`'s pod runs as that same
UID/GID. Since `log-extractor` needs a named pipe rather than a plain
file, the container entrypoint (`scripts/log-extractor-entrypoint.sh`)
creates one and tails `debug.log` into it.

Some log lines only appear if the corresponding `-debug=<category>` flag
is set on `bitcoind` (e.g. `-debug=validation`, `-debug=mempool`) - your
current `bitcoin.conf` doesn't set any, so log-extractor will still run
but some dashboard panels may stay sparse. Adding debug categories needs
the same `bitcoin.conf` change described next.

### p2p-extractor - needs one change to bitcoind's config

This is the one piece that genuinely requires touching `bitcoind`: it
needs to *dial out* to `p2p-extractor`, which only happens via an
`addnode=` (or `connect=`) line in `bitcoin.conf`. Your `bitcoind` chart
(`bitcoind-0.1.0`) only exposes `rpc.password` in its values - there's no
values-level hook to add extra config lines, so this can't be done purely
through that chart's `values.yaml`.

**Quick fix (works immediately, but gets reverted on the next `helm
upgrade bitcoind`)** - patch the Secret directly and restart the pod:

```bash
NEW_CONF=$(kubectl get secret bitcoind-bitcoind-conf -n bitcoind \
  -o jsonpath='{.data.bitcoin\.conf}' | base64 -d)
NEW_CONF="${NEW_CONF}
addnode=peer-observer-peer-observer-p2p-extractor.bitcoind.svc.cluster.local:9333"
NEW_CONF_B64=$(printf '%s' "$NEW_CONF" | base64 -w0)

kubectl patch secret bitcoind-bitcoind-conf -n bitcoind --type merge \
  -p "{\"data\":{\"bitcoin.conf\":\"$NEW_CONF_B64\"}}"

kubectl rollout restart deployment/bitcoind-bitcoind -n bitcoind
```

(Replace `peer-observer-peer-observer` with `<your-helm-release-name>-peer-observer`
if you installed this chart under a different release name.)

**Durable fix** - if you have the source of the `bitcoind-0.1.0` chart
checked out somewhere, add an `extraConfig` (or similar) values field to
its `bitcoin.conf` template so this survives `helm upgrade`. Happy to help
write that patch if you share the chart's `templates/` - I don't have it,
only what `helm get values`/`helm list` showed me.

Once `bitcoind` reconnects, `p2p-extractor`'s Service will show the
inbound connection and the "P2P Extractor" dashboard rows start
populating.

## Live per-peer detail (IP, software/version, ASN, country, everything)

Prometheus metrics only give you aggregate counts (by network, ASN,
connection type, etc) - correctly, since a metric time series per peer IP
is a classic cardinality anti-pattern. For an actual live table of
*every* connected peer with full detail (IP, `subversion` software+version
string, connection type, ping, bytes sent/recv, ASN, permissions, and
every other field `getpeerinfo` returns), this chart runs a small
`peers-api` service (`peersApi.enabled: true` by default, source in
`peers-api/`) that serves the latest snapshot as plain JSON - not a
metric, just a snapshot endpoint, meant for a Grafana table via the
**Infinity** (or JSON API) datasource plugin.

Rather than polling bitcoind separately, `peers-api` reuses
peer-observer's own `shared` crate (a `git` dependency straight from
their repo) to subscribe to the same NATS `rpc` subject rpc-extractor
already publishes `getpeerinfo` results on. Enrichment (GeoIP lookups,
client/version parsing, ASN/organization fallback resolution) happens
**once per NATS update** (every `bitcoind.queryInterval` seconds, 10s by
default), not once per HTTP request - every endpoint below just serves
whatever was last computed. This matters more than it might sound: with
6+ Infinity panels on the dashboard all auto-refreshing, per-request
enrichment meant a single dashboard load could fire several
near-simultaneous GeoIP lookup passes over the same peer set, which is
exactly the kind of burst that trips a free-tier rate limit - a very
plausible cause if you saw some aggregate panels intermittently come back
empty while others worked.

### Endpoints

- **`/peers.json`** - every currently connected peer. Raw fields come
  straight from
  [`rpc_extractor.proto`](https://github.com/peer-observer/peer-observer/blob/master/protobuf/rpc_extractor.proto)'s
  `PeerInfo` message (serde-serialized as-is): `address`, `network`,
  `mapped_as`, `services`, `bytes_sent`, `bytes_received`,
  `connection_time`, `ping_time`, `version`, `subversion`, `inbound`,
  `connection_type`, `transport_protocol_type`, `permissions`, and more.
  `peers-api` adds derived fields on top: `ip` (address with the port
  stripped), `client`/`major_version` (parsed from `subversion` -
  "Bitcoin Core"/"Bitcoin Knots"/etc + just the leading version number),
  `effective_asn`/`effective_asn_source` (bitcoind's own `mapped_as` when
  set, GeoIP's ASN otherwise), `effective_organization` (GeoIP's `org`,
  falling back to `isp` when blank), `subnet16` (the peer's real `/16`,
  e.g. `203.0.0.0/16`), and if `peersApi.geoipEnabled: true`:
  `geo_country`, `geo_countryCode`, `geo_city`, `geo_isp`, `geo_org`,
  `geo_as`, `geo_lat`, `geo_lon`.
- **`/by_asn.json`**, **`/by_organization.json`**, **`/by_client.json`**,
  **`/by_country.json`**, **`/by_subnet.json`** (inbound peers only) -
  the same enriched data, pre-aggregated server-side into a uniform
  `[{"label": "...", "count": N}, ...]` shape, sorted descending. These
  exist specifically so Grafana panels don't need to reproduce this
  aggregation themselves via `groupBy`/`filterByValue` transforms on
  `/peers.json` - that approach kept silently breaking in practice (null
  rows poisoning a `groupBy`, a "subnet" transform that turned out to
  just copy the full IP instead of truncating it, `org` being blank for
  most residential peers so everything collapsed into one bucket). Doing
  the grouping once, correctly, in Rust removes an entire category of
  "the chart looks empty/wrong for a subtle client-side reason" bugs.

This isn't auto-provisioned in the dashboard JSON, because the exact
Infinity datasource schema/UID depends on which plugin version is
installed in *your* Grafana, and getting that wrong would silently give
you a broken panel rather than a working one. It's a five-minute manual
setup instead:

1. **Install the plugin** (if not already present) - in your `grafana/grafana`
   Helm values:
   ```yaml
   plugins:
     - yesoreyeram-infinity-datasource
   ```
   then `helm upgrade` your Grafana release.
2. **Add the datasource**: Grafana → Connections → Data sources → Add →
   "Infinity". Base URL can be left blank (set per-query instead). Save.
3. **Add a panel**: panel type **Table** (or **Bar chart** / **Pie
   chart** for the aggregate endpoints), datasource **Infinity**, query
   type **JSON**, method **GET**, URL: any of the endpoints above, e.g.
   ```
   http://peer-observer-peer-observer-peers-api.bitcoind.svc.cluster.local:8080/by_asn.json
   ```
   (adjust `peer-observer-peer-observer` if you used a different release
   name), "Root Selector" left empty (every response here is already a
   flat array). For the aggregate endpoints, the two columns are just
   `label` and `count` - no further configuration needed.
4. Set the panel's refresh to match the dashboard's - rpc-extractor
   refreshes this data every `bitcoind.queryInterval` seconds (10s by
   default) regardless of how often the panel polls `peers-api`.

To also get country/city/ISP/lat/lon per peer, set
`peersApi.geoipEnabled: true` in `values.yaml` - see the comment there for
what this actually does (peer-observer itself has no concept of GeoIP,
bitcoind doesn't know a peer's location, so this is a small enrichment
`peers-api` does on top of the real data: one outbound lookup per unique
peer IP, cached indefinitely, against ip-api.com's free tier) and decide
if you're comfortable with that before turning it on.

## Peers on a map

Needs `peersApi.geoipEnabled: true` (adds `geo_lat`/`geo_lon` per peer, via
the same ip-api.com lookup used for country/city - see the earlier
section for what that means before enabling it) and the same Infinity
datasource from the peers table above.

**Individual peer pins (exact coordinates):**

Add a panel → type **Geomap** → datasource **Infinity** → same query
setup as the peers table (JSON, GET,
`http://peer-observer-peer-observer-peers-api.bitcoind.svc.cluster.local:8080/peers.json`) →
under the panel's **Map layers**, add a layer:
- **Layer type**: Markers
- **Location mode**: Coords
- **Latitude field**: `geo_lat`
- **Longitude field**: `geo_lon`

Each connected peer shows as a pin at its (approximate, city-level) actual
location - hover for the tooltip showing all fields (`address`,
`subversion`, `client`, `effective_asn`, `geo_country`, `geo_city`, etc,
since Infinity passes every column through).

**Ranked list per country instead of a map:** the
"Bitcoin Peer Intelligence & Geography" dashboard's "Peers by Country"
panel already does this - it's just a table against `/by_country.json`,
no transforms needed. If you specifically want country *bubbles on the
map itself* rather than a list, Grafana's Geomap panel supports a second
layer using **Location mode: Lookup** with a country-code field mapped
against its built-in country gazetteer - but the flat table is simpler
and was more reliable in practice, so that's what the shipped dashboard uses.

## Dashboard contents

Two dashboards ship in this chart:

### Bitcoin Core - peer-observer RPC Overview

(existing, unchanged) - node version, blockchain sync, mempool, network,
memory, and peer metrics.

### Bitcoin Peer Intelligence & Geography

New dashboard focused on *who* is connected and whether that's worth a
closer look:

- **Executive Summary** - at-a-glance numbers: total/inbound/outbound
  peers, cumulative and current surveillance-list matches, distinct
  client versions seen, misbehaving/evicted event counts.
- **Peer Map** - a Geomap panel plotting every connected peer at its
  actual (GeoIP-derived, city-level) coordinates via `peers-api` +
  Infinity, not country centroids.
- **Known Surveillance / Abuse List Matches** - the specific indicators
  peer-observer tracks: LinkingLion (a documented cluster of
  infrastructure believed to run many nodes for Bitcoin transaction
  surveillance), GMax/Monero banlists, Tor exit nodes, both as live
  counts of currently-connected peers and cumulative inbound-connection
  counters.
- **Network Concentration (ASN / Organization / Subnet)** - a donut
  chart (Organization) and bar chart (ASN), both computed server-side by
  `peers-api` with a real fallback chain (bitcoind's `mapped_as` when
  `-asmap` is configured, GeoIP otherwise; GeoIP's `org` falling back to
  `isp` when blank) - see "Live per-peer detail" above for why this
  replaced the earlier client-side-transform version of these panels,
  which silently produced empty/collapsed results in practice. Plus a
  real `/16`-subnet table (inbound peers only) and a ranked country list,
  and inbound IPv4 connection diversity.
- **Peer Software Fingerprints** - a "current snapshot" donut chart
  (client + major version, parsed server-side from each connected peer's
  `subversion` - works without `ebpf-extractor`) alongside an "over time"
  trend chart and raw user-agent bar chart (both from `ebpf-extractor`'s
  live capture, for when you want history rather than just the current
  moment).
- **Connection Behavior** - connection types, ping/timeoffset outliers,
  address-relay rate-limiting (excessive address-gossip probing is a
  known network-mapping technique).
- **Live Peers - Inbound vs Outbound** - two curated tables instead of
  one giant one: inbound (peers that found *you* - the direction that
  matters most for "who's watching me") and outbound (peers you or your
  node's discovery logic chose), each including the same derived fields
  (client, ASN, organization) as the charts above.

None of this proves any specific peer is hostile - legitimate
infrastructure (exchanges, block explorers, researchers) also runs many
nodes. It's meant to give you the same signals researchers use to spot
patterns, not a verdict.

**Caveat on the Geomap panel specifically**: it uses the Infinity
datasource's map-layer config, and I don't have a live Grafana to verify
Grafana's exact panel JSON schema for that against - I built it from the
plugin's public documentation and my best understanding of its
query/layer format, but there's real risk it needs adjustment (wrong
field names, wrong layer config keys, etc) once actually imported. Every
other Infinity-based panel now either queries one of `peers-api`'s
pre-aggregated endpoints directly (no transforms at all - just
`label`/`count` columns) or uses `/peers.json` with only Grafana's own
core `filterByValue`/`organize` transforms (stable, well-documented,
independent of the Infinity plugin's own schema) for the inbound/outbound
split - both are on much firmer ground than the Geomap panel is. Everything
else in both dashboards is plain Prometheus, verified against real metric
names. If the map specifically doesn't render correctly, the "Peers on a
map" section above walks through building it manually as a fallback, and
if you hit a specific error, paste it and I'll fix the JSON against what
Grafana actually says is wrong.



`dashboards/bitcoind-rpc-overview.json` (130+ panels across 11 rows),
built directly from the metric names registered in
[`tools/metrics/src/metrics.rs`](https://github.com/peer-observer/peer-observer/blob/master/tools/metrics/src/metrics.rs):

- **Node Overview, Blockchain, Mempool, Network Traffic & Node Memory,
  Peers, Address Manager, Fee Estimates & Chain Tx Stats, Orphan
  Transactions** - all from `rpc-extractor` (`peerobserver_rpc_*` metrics)
- **Live P2P Traffic** - from `ebpf-extractor` (`peerobserver_p2p_*`,
  `peerobserver_conn_*`, `peerobserver_mempool_added/removed/rejected/replaced`,
  `peerobserver_validation_*`)
- **P2P Extractor** - from `p2p-extractor` (`peerobserver_p2pextractor_*`)
- **debug.log Events** - from `log-extractor` (`peerobserver_log_*`)

If you disable any of `ebpfExtractor`/`p2pExtractor`/`logExtractor` in
`values.yaml`, their corresponding dashboard rows will just show "No
data" rather than erroring - the dashboard doesn't need to match exactly
which extractors you have running.
