# bitcoind Helm chart

Deploys a `bitcoind` (Bitcoin Core) full node using the [blockstream/bitcoind](https://hub.docker.com/r/blockstream/bitcoind) image, backed by local persistent storage.

## Important: image tag

You asked for version 31, but **`blockstream/bitcoind:31` does not exist on Docker Hub as of writing this chart** — the latest published tag is `30.2`. This chart defaults to `30.2`. Once a `v31` (or newer) tag is published, bump it with:

```bash
helm upgrade --install bitcoind ./bitcoind -n bitcoind --create-namespace --set image.tag=31
```

Check current tags any time: https://hub.docker.com/r/blockstream/bitcoind/tags

## Before installing

1. **Set the correct node name.** This chart uses a `local` PersistentVolume pinned to a specific node (same pattern as your vaultwarden setup). Run `kubectl get nodes` and set `persistence.nodeName` in `values.yaml` to match — it currently defaults to `nixos`.

2. **Confirm the hostPath exists and is writable** on that node:
   ```bash
   ssh admin@<server-ip> 'sudo mkdir -p /external/app-data/bitcoin/data/bitcoin && sudo chown -R 0:0 /external/app-data/bitcoin/data/bitcoin'
   ```
   (the image runs as root and expects to own its datadir — adjust ownership if you run the container as a non-root UID)

3. **Set a real RPC password** — either edit `values.yaml` or pass it at install time (recommended, keeps secrets out of git):
   ```bash
   --set rpc.password="$(openssl rand -hex 24)"
   ```

4. **Check disk space.** An unpruned mainnet node currently needs 700GB+. If you don't have that much room, enable pruning instead:
   ```yaml
   extraConfig:
     - "prune=50000"   # MiB to keep, e.g. ~50GB
   ```

## Install

```bash
helm install bitcoind ./bitcoind -n bitcoind --create-namespace
```

Or with overrides:

```bash
helm install bitcoind ./bitcoind -n bitcoind --create-namespace \
  --set persistence.nodeName=nixos \
  --set rpc.password="$(openssl rand -hex 24)" \
  --set image.tag=30.2
```

## Upgrade

```bash
helm upgrade --install bitcoind ./bitcoind -n bitcoind -f values.yaml
```

## What this chart creates

- `PersistentVolume` — local storage pinned to `persistence.nodeName`, pointed at `persistence.hostPath`
- `PersistentVolumeClaim` — binds to that PV
- `Secret` — generated `bitcoin.conf` (RPC credentials, network selection, extra config)
- `Deployment` — single replica, `Recreate` strategy (only one pod can hold the RWO volume at a time)
- `Service` — exposes P2P (`8333`) and RPC (`8332`)

## Monitoring (Prometheus + Grafana)

This chart now includes a `bitcoind-exporter` sidecar ([Primexz/bitcoind-exporter](https://github.com/Primexz/bitcoind-exporter)) and a `ServiceMonitor` for kube-prometheus-stack.

1. **Check the ServiceMonitor label matches your Prometheus.** kube-prometheus-stack's Prometheus only scrapes ServiceMonitors matching a specific label — by default this chart assumes `release: monitoring` (matching `helm install monitoring prometheus-community/kube-prometheus-stack ...`). Confirm with:
   ```bash
   kubectl get prometheus -n monitoring -o yaml | grep -A5 serviceMonitorSelector
   ```
   If it's different, override with `--set metrics.serviceMonitor.releaseValue=<your-value>`.

2. **Apply the upgrade:**
   ```bash
   helm upgrade --install bitcoind ./bitcoind -n bitcoind -f values.yaml
   ```

3. **Confirm Prometheus sees the target:**
   ```bash
   kubectl get servicemonitor -n bitcoind
   ```
   Then in Prometheus's UI (`kubectl port-forward -n monitoring svc/monitoring-kube-prometheus-prometheus 9090:9090`), check **Status → Targets** for `bitcoind`.

4. **Import the dashboard in Grafana.** There isn't a bundled dashboard JSON in this chart — instead, import the exporter's official dashboard directly in the Grafana UI: **Dashboards → New → Import**, and enter dashboard ID **21351** (https://grafana.com/grafana/dashboards/21351). Point it at your Prometheus datasource when prompted.

Note: the exporter image is pinned to `latest` since Primexz/bitcoind-exporter doesn't currently publish versioned tags — worth checking back periodically in case that changes, so you can pin a specific version.

## Notes

- **Never expose the RPC port outside your trusted network.** `rpc.allowIp` defaults to the cluster pod CIDR (`10.42.0.0/16`, matching k3s's default) — tighten this further if needed, and keep `service.type: ClusterIP` unless you have a specific reason to change it.
- Initial sync will take a long time and use significant CPU/disk I/O. Watch progress with:
  ```bash
  kubectl logs -f deploy/bitcoind-bitcoind -n bitcoind
  ```
