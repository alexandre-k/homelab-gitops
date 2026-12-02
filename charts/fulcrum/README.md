# fulcrum Helm chart

Deploys [Fulcrum](https://github.com/cculianu/Fulcrum) (`cculianu/fulcrum:v2.1.0`, matching your existing setup), pointed at your `bitcoind` deployment and reusing your existing ~45GB+ index rather than resyncing from scratch.

## Storage path

If migrating an existing Umbrel/Docker Compose Fulcrum installation, point `persistence.hostPath` at the **inner** `data/fulcrum` subdirectory (which contains `fulc2_db`), not the top-level app directory. Default `persistence.hostPath` is `/var/lib/fulcrum`.

## What was intentionally left out

The original `docker-compose.yml` also included an `app_proxy` container and a `tor` sidecar — these are Umbrel-specific (its app store's reverse proxy and Tor hidden-service support), not something Fulcrum itself needs to function. This chart deploys **only Fulcrum**. If you want Tor hidden-service access preserved, that can be added as a second container in the same pod, sharing the network namespace — ask if you want that added.

## Before installing

1. Optionally set `persistence.nodeName` to match `kubectl get nodes` if pinning the PV to a specific node.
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
  --set persistence.nodeName=<your-node-name> \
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
