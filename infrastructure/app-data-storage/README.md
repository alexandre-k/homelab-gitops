# app-data storage

Every app's persistent data is a PVC with `storageClassName: app-data`. That name
is the whole contract between apps and storage: apps never name a node, a path
or a cloud disk type. What provides `app-data` is chosen **per cluster**, in one
line, so an app moves between the home node and Google Cloud without editing it.

| Backend | Folder | Provides `app-data` as |
|---|---|---|
| `local-path` | `local-path/` | a folder under `/external/app-data` on the k3s node, created on first use ([local-path-provisioner](https://github.com/rancher/local-path-provisioner) v0.0.38) |
| `gke-pd` | `gke-pd/` | one Google Persistent Disk (`pd-balanced`) per PVC, through the GKE PD CSI driver |

Both backends keep the same guarantees: a volume is created on first use
(`WaitForFirstConsumer`), and deleting a PVC never deletes its data
(`reclaimPolicy: Retain`).

The backend is picked in `clusters/<cluster>/app-data-storage.yaml`, a Flux
Kustomization that every other layer waits for:

```yaml
spec:
  path: ./infrastructure/app-data-storage/local-path   # or ./infrastructure/app-data-storage/gke-pd
```

## Rules for apps (so they stay portable)

- Name `storageClassName: app-data`, nothing else. No `PersistentVolume` objects,
  no `hostPath` volumes, no `nodeSelector`/`nodeName` for storage.
- Get file ownership from the pod's `securityContext.fsGroup` (with
  `runAsUser`/`runAsGroup`). That works on both backends. The
  `app-data.home.arpa/*` and `volumeType` PVC annotations below are local-path
  extras; other backends ignore them.
- Request an honest size. local-path ignores it, but on GKE it is the disk you
  get and pay for, and it can only grow (`allowVolumeExpansion: true`), never shrink.
- `ReadWriteOnce` means one **node**. On the single home node, pods sharing a
  PVC always land together; on a multi-node cluster they need pod affinity, or
  a ReadWriteMany backend (see "Adding a backend").

## Running some apps on GKE

1. Create the GKE cluster's Flux entry point, `clusters/<gke-cluster>/`, from
   `clusters/prod/`: copy `app-data-storage.yaml` with
   `path: ./infrastructure/app-data-storage/gke-pd`, plus the infrastructure
   and apps layers you want there. Keep its app list to the apps that move
   (and drop them from the home cluster's `apps/kustomization.yaml` once
   they run on GKE). Nothing under `apps/<app>/` changes.
2. Move each app's data with `scripts/copy-app-data.sh`, one app at a time (see the next section).

To move a whole cluster instead (e.g. retire the home node), the same applies,
with every app.

## Moving an app's data to another backend

`scripts/copy-app-data.sh` copies one PVC into another, in the same cluster or
across clusters (`kubectl` contexts), whatever the StorageClass on either side.
It keeps numeric ownership, modes, symlinks and timestamps, refuses a non-empty
destination unless you pass `--replace`, and compares entry counts at the end.

For each app:

1. **Stop the app at home**: `flux suspend kustomization apps` (or the app's
   HelmRelease), then scale its workloads to 0. Nothing may write during the copy.
2. **Create the destination PVC on GKE before the app runs there**:
   - plain PVCs (`apps/<app>/storage.yaml`): `kubectl --context gke apply -f apps/<app>/namespace.yaml -f apps/<app>/storage.yaml`;
   - PVCs made by a chart (bitcoind, fulcrum, bark-wallet, bisq2, cln): let
     Flux install the app on GKE, then immediately suspend it and scale it to 0,
     and copy with `--replace` (the copy then replaces whatever the first
     start created).
3. **Copy**:
   ```bash
   scripts/copy-app-data.sh home vaultwarden vaultwarden-appdata  gke vaultwarden vaultwarden-appdata
   ```
   In a namespace that enforces the `restricted` Pod Security level (e.g.
   `product-research`), add `--uid <the app's UID>`, since copy pods cannot run as root there.
4. **Start the app on GKE** (add it to that cluster's app list / resume), check
   it, then remove it from the home cluster. The home folder stays on disk
   until you delete it.

Notes per app:

- **bitcoind / fulcrum** (~1.1 TB / ~200 GB): resyncing on GKE is usually
  faster and cheaper than pushing the data through a home uplink. Just let them
  start on an empty disk.
- **immich**: `immich-photoprism-photos` requests 1Gi because local-path ignores
  sizes. Set it (and `immich-library-appdata`, 500Gi) to the real size before
  creating them on GKE.
- **cln**: `app` and `lightningd` share `*-lightningd-data`. On a multi-node
  cluster, keep them on one node with pod affinity, or the second pod cannot
  attach the disk. Copy `hsm_secret` with the rest and verify it before starting:
  without it the funds are gone.
- **hermes-agent**: the manual `signal-sidecar`/`signal-link` pods share
  `hermes-agent-appdata` with Hermes; the same one-node rule applies.
- **PostgreSQL (CNPG)** is not an app-data PVC (see below). Move it with CNPG
  itself: on GKE set `storage.storageClass: app-data` in `apps/postgresql/cluster.yaml`,
  drop the static PV from `apps/postgresql/namespace.yaml`, and bootstrap the new
  cluster from a backup (`bootstrap.recovery`) or a `pg_dump`.
- **Dynamic PVCs with no StorageClass** (Grafana, Prometheus, Loki, Immich ML
  cache, bitcoind Tor) use each cluster's default class (`local-path` on k3s,
  `standard-rwo` on GKE) and need no change. Copy bitcoind's Tor volume to keep
  its onion address.

## Switching the backend of a running cluster

Changing `path` in `app-data-storage.yaml` only swaps the StorageClass:

- Already bound PVCs keep their existing volumes; nothing is moved or deleted.
  Flux prunes the old backend's objects (for local-path, its provisioner, so
  folders it already provisioned keep working but no new ones are created).
- A StorageClass's provisioner cannot be edited in place. If Flux reports that,
  delete the old one once (`kubectl delete storageclass app-data`; bound
  volumes are not affected) and reconcile `app-data-storage`.
- To move existing data onto the new backend, give each app a new PVC name
  and copy into it with `scripts/copy-app-data.sh` (a PVC's class cannot be
  changed in place either).

## Adding a backend

Add `infrastructure/app-data-storage/<name>/` with a `kustomization.yaml` whose
resources define a StorageClass named `app-data` (plus any controller it needs),
and point a cluster's `app-data-storage.yaml` at it. Examples: Filestore
(`filestore.csi.storage.gke.io`, ReadWriteMany, 1 TiB minimum) when several pods
on different nodes must share a volume, or `pd-ssd` for databases.

---

# The local-path backend

Before it, each app had a hand-written static `PersistentVolume` (or a raw
`hostPath`) and someone had to `mkdir`/`chown` its folder on the node first, or
the pod failed with `MountVolume.NewMounter initialization failed ... path
"/external/app-data/<app>" does not exist`.

It is separate from k3s's own `local-path` (kube-system, base path
`/var/lib/rancher/k3s/storage`): it uses its own provisioner name
(`app-data.home.arpa/local-path`), so the two never compete for a PVC, and
nothing on the node has to change.

## Using it in an app (local-path extras)

```yaml
apiVersion: v1
kind: PersistentVolumeClaim
metadata:
  name: myapp-data
  namespace: myapp
  # All optional:
  annotations:
    app-data.home.arpa/path: myapp          # folder; default <namespace>/<pvc-name>
    app-data.home.arpa/uid: "1000"          # owner of a NEW folder
    app-data.home.arpa/gid: "1000"
    app-data.home.arpa/mode: "0750"         # default 0750 with uid, 0777 without
spec:
  accessModes: [ReadWriteOnce]
  storageClassName: app-data
  resources:
    requests:
      storage: 1Gi
```

| Behaviour | Why |
|---|---|
| Folder missing → created (owned by `uid`/`gid` if given) | no more manual `mkdir` |
| Folder exists → used as is, ownership and mode untouched | apps keep their data; a re-created PVC finds its data again |
| PVC deleted → folder kept, PV left `Released` | `reclaimPolicy: Retain`; the teardown script never deletes |
| `local` PV by default | the pod's `securityContext.fsGroup` is applied, so non-root apps work without a chown |
| PVC annotation `volumeType: hostPath` | old hostPath behaviour: kubelet never changes ownership (used by migrated apps whose data was on hostPath, so their files are not re-chowned) |
| Path outside `/external/app-data` (e.g. `../`) → refused | checked by the setup script in `local-path/configmap.yaml` |

Capacity in `resources.requests.storage` is not enforced (it is a folder on one
disk); keep it roughly honest for readability.

## Where each app's data is

Every existing app was moved onto `app-data` with its folder pinned by
`app-data.home.arpa/path` to exactly where its data already was. No data moves.

| App | PVC | Folder under `/external/app-data` |
|---|---|---|
| bark-wallet | `bark-wallet-appdata` (chart) | `bark-wallet` |
| bisq2 (disabled) | `bisq2-node-appdata` (chart) | `bisq2-node` |
| bitcoind | `bitcoind-bitcoind-appdata`, `bitcoind-bitcoind-tor-appdata` (chart) | `bitcoin/data/bitcoin`, `bitcoin/data/tor` |
| cln (suspended) | `*-lightningd-data`, `*-app-config`, `*-tor-data` (chart) | `core-lightning/data/{lightningd,app,tor}` |
| forgejo (disabled) | `forgejo-appdata` | `forgejo` |
| fulcrum | `fulcrum-fulcrum-appdata` (chart) | `fulcrum/data/fulcrum` |
| hermes-agent | `hermes-agent-appdata` | `hermes-agent` |
| immich | `immich-library-appdata`, `immich-photoprism-photos` | `immich/library`, `photos` (read-only) |
| karakeep | `karakeep-appdata`, `karakeep-meilisearch-appdata` | `karakeep/data`, `karakeep/meilisearch` |
| llama-swap | `llama-models` | `llama/models` |
| matrix | `continuwuity-appdata`, `matrix-{signal,linkedin,whatsapp,email}-appdata` | `matrix/continuwuity`, `matrix/matrix-{signal,linkedin,whatsapp,email}` |
| product-research | `product-research-appdata` | `product-research` (new) |
| rustical | `rustical-appdata` | `rustical` (new) |
| vaultwarden | `vaultwarden-appdata` | `vaultwarden/data` |
| vikunja | `vikunja-appdata` | `vikunja` (new) |

PVC names changed (`…-appdata`) because a PVC's StorageClass cannot be edited in
place: Flux/Helm create the new PVC and prune the old PVC and static PV. Deleting
a static `local`/`hostPath` PV never touches the files on disk.

### Not moved, on purpose

- **PostgreSQL (CNPG)** keeps its static PV `postgresql-local-pv`
  (`/external/app-data/postgresql`, `hostPath` `DirectoryOrCreate`, so it never
  needs a manual `mkdir` either). CNPG owns its PVC (`postgres-1`) and cannot
  re-attach an existing data directory through a new StorageClass; moving it
  means adding a replica on `app-data` and switching over, which is a separate,
  deliberate change.
- **Dynamic PVCs on k3s's `local-path`** (Grafana, Prometheus, Loki, Immich ML
  cache, bitcoind's Tor keys): already auto-provisioned, no manual step ever.
  They live under `/var/lib/rancher/k3s/storage`. Moving one means copying its
  data; for bitcoind's Tor volume a fresh volume would change the onion address.

## Node requirements

1. `/external` must be mounted **before k3s starts**. If it is not, the
   provisioner (like the old `DirectoryOrCreate` volumes) creates empty folders
   on the root disk and apps start with no data. On NixOS:
   ```nix
   systemd.services.k3s.unitConfig.RequiresMountsFor = [ "/external/app-data" ];
   ```
2. Nothing else. Folders are created by short-lived helper pods
   (`helper-pod-create-*` in `app-data-storage`) running busybox as root.

## Troubleshooting

```bash
kubectl get pvc -A | grep app-data             # Pending is normal until a pod uses it (WaitForFirstConsumer)
kubectl -n app-data-storage logs deploy/app-data-provisioner
kubectl get pv -o custom-columns=NAME:.metadata.name,CLAIM:.spec.claimRef.name,PATH:.spec.local.path,HOSTPATH:.spec.hostPath.path
```
