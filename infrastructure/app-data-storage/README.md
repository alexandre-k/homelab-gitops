# app-data storage

Every app's persistent data lives in a folder under `/external/app-data` on the
node. Before this, each app had a hand-written static `PersistentVolume` (or a
raw `hostPath`) and someone had to `mkdir`/`chown` its folder on the node first,
or the pod failed with `MountVolume.NewMounter initialization failed ... path
"/external/app-data/<app>" does not exist`.

This folder runs a dedicated [local-path-provisioner](https://github.com/rancher/local-path-provisioner)
(v0.0.38, the same software k3s bundles) behind one StorageClass, `app-data`.
A PVC on that class gets its folder created on the node automatically, the first
time a pod uses it.

It is separate from k3s's own `local-path` (kube-system, base path
`/var/lib/rancher/k3s/storage`): it uses its own provisioner name
(`app-data.home.arpa/local-path`), so the two never compete for a PVC, and
nothing on the node has to change.

## Using it in an app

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
| Path outside `/external/app-data` (e.g. `../`) → refused | checked by the setup script in `configmap.yaml` |

Capacity in `resources.requests.storage` is not enforced (it is a folder on one
disk); keep it roughly honest for readability.

## Where each app's data is

Every existing app was moved onto `app-data` with its folder pinned by
`app-data.home.arpa/path` to exactly where its data already was. No data moves.

| App | PVC | Folder under `/external/app-data` |
|---|---|---|
| bark-wallet | `bark-wallet-appdata` (chart) | `bark-wallet` |
| bisq2 (disabled) | `bisq2-node-appdata` (chart) | `bisq2-node` |
| bitcoind | `bitcoind-bitcoind-appdata` (chart) | `bitcoin/data/bitcoin` |
| cln (suspended) | `*-lightningd-data`, `*-app-config`, `*-tor-data` (chart) | `core-lightning/data/{lightningd,app,tor}` |
| forgejo (disabled) | `forgejo-appdata` | `forgejo` |
| fulcrum | `fulcrum-fulcrum-appdata` (chart) | `fulcrum/data/fulcrum` |
| hermes-agent | `hermes-agent-appdata` | `hermes-agent` |
| immich | `immich-library-appdata`, `immich-photoprism-photos` | `immich/library`, `photos` (read-only) |
| karakeep | `karakeep-appdata`, `karakeep-meilisearch-appdata` | `karakeep/data`, `karakeep/meilisearch` |
| llama-swap | `llama-models` | `llama/models` |
| matrix | `continuwuity-appdata`, `matrix-{signal,linkedin,whatsapp,email}-appdata` | `matrix/continuwuity`, `matrix/matrix-{signal,linkedin,whatsapp,email}` |
| product-research | `product-research-appdata` | `product-research` (new) |
| vaultwarden | `vaultwarden-appdata` | `vaultwarden/data` |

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
