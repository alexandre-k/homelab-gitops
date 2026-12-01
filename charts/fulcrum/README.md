# fulcrum Helm chart

Deploys [Fulcrum](https://github.com/cculianu/Fulcrum) (`cculianu/fulcrum:v2.1.0`, matching your existing setup), pointed at your `bitcoind` deployment and reusing your existing ~45GB+ index rather than resyncing from scratch.

## Critical: which directory gets mounted

Your data lives at `/external/app-data/fulcrum/`, but Fulcrum itself only ever used the **inner** `data/fulcrum` subdirectory (per the original `docker-compose.yml`: `${APP_DATA_DIR}/data/fulcrum:/data`). This chart's `persistence.hostPath` defaults to:

```
/external/app-data/fulcrum/data/fulcrum
```

**Do not point this at the top-level `/external/app-data/fulcrum` folder** — that contains unrelated files (`docker-compose.yml`, `torrc`, `umbrel-app.yml`, etc.) and not the actual `fulc2_db` index. Mounting the wrong path won't necessarily error — Fulcrum may just start indexing into an empty directory, silently triggering a full resync that will take a very long time and hammer your bitcoind node.

## What was intentionally left out

The original `docker-compose.yml` also included an `app_proxy` container and a `tor` sidecar — these are Umbrel-specific (its app store's reverse proxy and Tor hidden-service support), not something Fulcrum itself needs to function. This chart deploys **only Fulcrum**. If you want Tor hidden-service access preserved, that can be added as a second container in the same pod, sharing the network namespace — ask if you want that added.

## Before installing

1. Set `persistence.nodeName` to match `kubectl get nodes` (defaults to `nixos`).
2. Confirm `bitcoind.host` matches your actual bitcoind Service name/namespace. Default assumes `helm install bitcoind ./bitcoind -n bitcoind`, giving `bitcoind-bitcoind.bitcoind.svc.cluster.local`. Check with:
   ```bash
   kubectl get svc -n bitcoind
   ```
3. Pass your real RPC password at install time rather than leaving it in `values.yaml`:
   ```bash
   --set bitcoind.rpcPassword=helloworld
   ```

## Install

```bash
helm install fulcrum ./fulcrum -n fulcrum --create-namespace \
  --set persistence.nodeName=nixos \
  --set bitcoind.rpcPassword=helloworld
```

## After installing — confirm it didn't resync

```bash
kubectl logs -f deploy/fulcrum-fulcrum -n fulcrum
```
You want to see it catching up quickly from its last known block height, not a "SynchMempool"/full index rebuild starting from block 0. If it looks like it's rebuilding from scratch, stop it immediately and double check `persistence.hostPath`.

## Monitoring — status

Unlike bitcoind, **there's no maintained Prometheus exporter for Fulcrum**. This chart enables Fulcrum's built-in `stats` HTTP endpoint (JSON, not Prometheus format) and exposes it via the Service — it doesn't wire up scraping or a dashboard yet.

**Note on configuration:** Fulcrum only reads environment-variable config if you explicitly pass `_ENV_` as its positional config argument — passing env vars alone (as earlier versions of this chart did) silently does nothing except for `RPCUSER`/`RPCPASSWORD`, which have a documented fallback. This chart now uses a real `fulcrum.conf` (mounted from a Secret) instead, which is unambiguous and covers every setting including `peering`/`announce`, which have no CLI-flag equivalent at all.

**To finish the metrics wiring**, apply the upgrade, then inspect what stats actually returns:
```bash
helm upgrade --install fulcrum ./fulcrum -n fulcrum -f values.yaml
kubectl port-forward deploy/fulcrum-fulcrum -n fulcrum 8081:8081
curl -s http://localhost:8081/stats | head -100
```
Paste that output back and I'll build an accurate `json_exporter` sidecar + `ServiceMonitor` + a hand-built Grafana dashboard from the real field names, rather than guessing at a schema.

## Networking note

Fulcrum needs to reach bitcoind's RPC port (`8332`) across namespaces (`fulcrum` → `bitcoind`). This works by default with k3s's flat pod network and no NetworkPolicies in place — if you've added any NetworkPolicies since we last touched the cluster, you may need to explicitly allow this cross-namespace traffic.
