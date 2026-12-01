# core-lightning (Helm chart)

Ported from [getumbrel/umbrel-apps/core-lightning](https://github.com/getumbrel/umbrel-apps/blob/master/core-lightning/docker-compose.yml).

Deploys three components:
- **lightningd** — the Core Lightning daemon (`elementsproject/lightningd`)
- **app** — the web UI / API gateway (`cln-application`)
- **tor** *(optional, disabled by default)* — for hidden-service access

## Before you install

The original compose file runs inside Umbrel, which supplies a bundled Bitcoin
node and Tor proxy for free. On plain Kubernetes you have to supply those
yourself:

1. **Bitcoin node** — set `bitcoind.host`, `bitcoind.rpcUser`, `bitcoind.rpcPort`
   and `bitcoind.rpcPassword` (or `bitcoind.existingSecret`) in `values.yaml`
   to a reachable, RPC-enabled bitcoind.
2. **Data directory** — defaults to hostPath, pointed at
   `/external/app-data/core-lightning` on whichever node the pods land on
   (see `storage.nodeSelector`). Switch `storage.type` to `pvc` for a
   proper multi-node k8s deployment instead.
3. **Tor** *(optional)* — set `tor.enabled: true`, and `tor.controlPassword`
   / `tor.controlPasswordHash` (see comments in `values.yaml` for how to
   generate the hash).

## Install

```bash
helm install cln . -f values.yaml
```

## If you're pointing this at an existing data directory

If `/external/app-data/core-lightning` already has data in it from a prior
Umbrel install, reuse it as-is rather than starting fresh — the chart's
hostPath defaults now match that layout directly:
- `data/app` → mounted as the app's config dir (already has `config.json`)
- `data/lightningd` → mounted as `lightningd.dataPath` (has the `bitcoin/`
  subfolder with certs/hsm_secret, plus `.commando-env` at its root)
- `data/c-lightning-rest` → not used by this chart; it's a leftover from an
  older c-lightning-rest-based setup (CLN now serves REST via `clnrest`
  built into lightningd itself). Safe to ignore.

Note `data/app` and the `bitcoin/` subfolder are owned by `root` on disk —
if your containers run as a non-root user you may hit permission errors and
need to either chown the host directory or add a `securityContext` running
as root/matching uid for the affected containers.

## Known caveats vs. the original compose file

- The compose file used static container IPs on a custom docker network
  (`APP_CORE_LIGHTNING_IP`, `APP_CORE_LIGHTNING_DAEMON_IP`, etc). This chart
  replaces those with normal Kubernetes Service DNS names.
- `LIGHTNING_VARS_FILE` (the commando rune file lightningd generates) points
  at `<lightningd.dataPath>/.commando-env` — this sits at the root of the
  lightning-dir, *not* inside the per-network subfolder, and is named
  `.commando-env` rather than `commando.conf`. Confirmed against a real
  data directory; the client/server TLS certs (`client.pem`, `ca.pem`, etc.)
  do still live under the per-network subfolder as originally assumed.
- `hsm_secret` is created by lightningd on first run inside the data
  directory. **Back it up** — it's the key to any on-chain/channel funds.
- Tor hidden-service addresses (`LIGHTNING_TOR_HOST`, etc.) aren't known
  until after lightningd's first boot, so those envs start empty when
  `tor.enabled: true` — fill them in once you have the `.onion` address.
- The `p2p` port is ClusterIP-only by default so nothing on the outside
  internet can open a channel to you. Set `lightningd.service.type` to
  `LoadBalancer` (or add your own Ingress/NodePort) if you want to accept
  inbound peer connections.
