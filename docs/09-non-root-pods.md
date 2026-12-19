# 09 · No pod runs as root

Standing rule: **no pod runs as root unless it strictly has to.** Every other pod
runs with the Pod Security "restricted" settings:

```yaml
spec:
  securityContext:              # pod
    runAsNonRoot: true
    runAsUser: <uid>            # numeric, so kubelet can verify it is not 0
    runAsGroup: <gid>
    fsGroup: <gid>              # when the pod has a volume it writes to
    fsGroupChangePolicy: OnRootMismatch
    seccompProfile:
      type: RuntimeDefault
  containers:
    - securityContext:          # every container, init containers too
        allowPrivilegeEscalation: false
        capabilities:
          drop: ["ALL"]
```

## How it is enforced

| Guard | What it does |
|---|---|
| `scripts/check-pod-security.py` (in `scripts/validate.sh`, so CI and `just validate`) | Renders the whole cluster with `flate build all --path clusters/prod` and fails on any pod template (Deployment, StatefulSet, DaemonSet, Job, CronJob, Pod), from local manifests or upstream charts, that misses one of the settings above or uses host namespaces. |
| `policy/pod-security-exceptions.yaml` | The only way past the check: namespace, kind, name, optionally containers, and a **reason**. An entry that no longer matches anything fails the check, so the list stays accurate. |
| Namespace labels `pod-security.kubernetes.io/*` | Kubernetes' built-in admission. `enforce: restricted` refuses a non-compliant pod even when it was applied by hand. |

Namespace labels:

| Namespace | enforce | warn / audit | Why |
|---|---|---|---|
| bark-wallet, bitcoind, fulcrum, matrix, vaultwarden, ai, immich, firebase, cloudflare, karakeep, billing, product-research, ai-bridge, security, trailgraph, liana-web | restricted | restricted | Fully compliant |
| hermes-agent | baseline | restricted | hermes-agent's s6 init needs root (exception below) |
| postgresql | none | restricted | Pods are made by the CNPG operator (compliant), not rendered from Git, so CI cannot check them. Warn only, so a surprise never blocks the database |
| monitoring | none | restricted | node-exporter and otel-collector are exceptions |
| app-data-storage | privileged | | Its helper pods create and chown folders on the node |

## Exceptions (need root or host access)

| Workload | Runs as | Why it can't be avoided | What still limits it |
|---|---|---|---|
| `hermes-agent/hermes-agent` (container `hermes-agent`) | root, then drops to 10000 | The image's s6-overlay `/init` chowns `/opt/data` and drops each service to the hermes user with `s6-setuidgid`. It exits on purpose when started as any other UID. | Only CHOWN, DAC_OVERRIDE, FOWNER, SETUID, SETGID, KILL; no escalation; RuntimeDefault seccomp. Its init container runs as 10000. |
| `monitoring/otel-collector` (DaemonSet) | root | Reads `/var/log/pods` (hostPath). Kubelet writes pod logs `root:root 0640`. | No capabilities at all, read-only root filesystem, no escalation, RuntimeDefault seccomp. |
| `monitoring/*node-exporter` (DaemonSet) | 65534 (not root) | Node metrics need the host network and PID namespaces and read-only mounts of `/proc`, `/sys`, `/`. | Non-root. |
| `kube-system/tetragon` (DaemonSet) | root, privileged | eBPF sensor: loading BPF programs and kprobes needs a privileged container. Feeds sec-sentinel. | Pinned chart version, no other workloads in its namespace from this repo. |
| `app-data-storage` helper pods (`helper-pod-create-*`) | root | Created at runtime by the provisioner to `mkdir`/`chown` the new folder on the node. Not rendered from Git, so not in the exceptions file. The provisioner itself runs as 65534. | Short-lived busybox, pinned by digest; the setup script refuses paths outside `/external/app-data`. |

Not deployed (commented out in `apps/kustomization.yaml`): bisq2, cln, forgejo,
martin, peer-observer-exporter, robosats. They were not changed. Re-enabling one
runs it through the check, which lists exactly what to fix (bisq2 has a root init
container; peer-observer's eBPF extractor is privileged and would need an exception).

## What changed per app, and what you must do on the node

Run the node commands **before merging**. Root can still use the files after a
`chown`, so the apps keep working while you do it; after the merge they need it.
`chown`/`chmod` only change ownership and modes, never contents: no data is lost.

| App | Now runs as | Data ownership | Node action |
|---|---|---|---|
| bitcoind (bitcoind, tor, exporter) | 1000 | Root init containers used to `chown -R 1000:1000` on every start, so it is already 1000. The data volume is `local`: fsGroup 1000 with OnRootMismatch, so kubelet no longer walks 1 TB on every start. | None (check below) |
| fulcrum | 1000 (unchanged) | Already 1000; now OnRootMismatch | None |
| bark-wallet barkd / api / web | 1000 / 1000 / 101 | barkd used to `chown -R 1000:1000 /data` as root, then drop to 1000 | None (check below) |
| continuwuity, mautrix-signal, postmoogle | 1000, 1337, 10001 (unchanged) | Already theirs | None |
| mautrix-whatsapp, mautrix-linkedin | 1337 (init steps were root) | The root init step `chown -R 1337:1337 /data` ran on every start | None (check below) |
| vaultwarden | 1000 (was root) | `local` volume: on the first start kubelet gives group 1000 read/write on every existing file (fsGroup), whatever its owner | None. Optional, for tidy ownership: `sudo chown -R 1000:1000 /external/app-data/vaultwarden/data` |
| immich server + machine-learning | 1000 (was root) | Library and ML cache were written by root; both are hostPath-type, so fsGroup does not apply | **Required**, see below |
| immich valkey | 999:1000 | emptyDir | None |
| llama-swap | 10001, image `unified-vulkan-rootless` | Models and config are mounted read-only | Make sure models are world-readable, see below |
| grafana | 472 (unchanged) | The chart's root `init-chown-data` container is disabled; it chowned to 472 on every start, so it already is | None (check below) |
| hermes-agent | exception (seed-config init now runs as 10000) | s6 only fixes ownership inside `/opt/data` once the main container runs, and the init container runs first. If the folder itself is not owned by 10000 (for example `admin:1000 0700` after a copy), seed-config fails with Init:Error | `sudo chown -R 10000:10000 /external/app-data/hermes-agent` |

### Required: Immich

```bash
# Library (uploads, thumbnails, encoded video) -> the immich user
sudo chown -R 1000:1000 /external/app-data/immich/library

# Machine-learning model cache (k3s local-path volume)
sudo chown -R 1000:1000 /var/lib/rancher/k3s/storage/*_immich_*machine-learning-cache*

# PhotoPrism originals are mounted read-only: they must be readable by 1000.
# List anything that is not (no output = fine):
sudo find /external/app-data/photos \( -type f ! -perm -o=r \) -o \( -type d ! -perm -o=rx \) | head
# If that printed files, make them readable without changing their owner:
sudo chmod -R o+rX /external/app-data/photos
```

### Check: llama-swap models

```bash
# No output = every model is readable by the non-root user
sudo find /external/app-data/llama/models \( -type f ! -perm -o=r \) -o \( -type d ! -perm -o=rx \) | head
# If needed:
sudo chmod -R o+rX /external/app-data/llama/models
```

### Check: data that should already have the right owner

Each line shows `uid:gid mode path`. Expected owner on the right.

```bash
sudo stat -c '%u:%g %a %n' \
  /external/app-data/bitcoin/data/bitcoin            `# 1000:1000` \
  /external/app-data/fulcrum/data/fulcrum            `# 1000:1000` \
  /external/app-data/bark-wallet                     `# 1000:1000` \
  /external/app-data/matrix/continuwuity             `# 1000` \
  /external/app-data/matrix/matrix-signal            `# 1337` \
  /external/app-data/matrix/matrix-whatsapp          `# 1337:1337` \
  /external/app-data/matrix/matrix-linkedin          `# 1337:1337` \
  /external/app-data/matrix/matrix-telegram          `# 1337:1337` \
  /external/app-data/matrix/matrix-discord           `# 1337:1337` \
  /external/app-data/matrix/matrix-slack             `# 1337:1337` \
  /external/app-data/matrix/matrix-email             `# 10001` \
  /external/app-data/bitcoin/data/tor                `# 1000:1000, mode 700` \
  /var/lib/rancher/k3s/storage/*_monitoring_*grafana* `# 472:472`
```

If one is not as expected (for example a folder restored from a backup as root),
chown it recursively to the owner shown, e.g.
`sudo chown -R 1337:1337 /external/app-data/matrix/matrix-whatsapp`.

A **fresh** folder needs nothing: `app-data` creates it with the PVC's
`app-data.home.arpa/uid`/`gid` annotations (the matrix PVCs now carry them) or
world-writable, and `local` volumes also get the pod's fsGroup. bitcoind's Tor
volume is on `app-data` too, created `1000:1000` mode `0700`, so Tor starts on a
fresh install without a chown.

## After the merge

```bash
flux reconcile kustomization apps --with-source
kubectl get pods -A | grep -v -E 'Running|Completed'
# Anything that is not Running: the usual cause is a folder with the wrong owner
kubectl -n <ns> logs <pod> --all-containers | grep -i -E 'permission|denied|EACCES'
# Pod Security warnings/refusals show up as events
kubectl get events -A --field-selector reason=FailedCreate | grep -i 'violates PodSecurity'
```

## Adding an app

Copy the securityContext at the top of this page. Pick the UID the image is
built for (`docker inspect -f '{{.Config.User}}' <image>`; a name is not
enough, give the number), set `fsGroup` to its group, and give the PVC the
matching `app-data.home.arpa/uid`/`gid`. If the image insists on root, look for
a rootless variant or a `PUID`/`--user` option first; only then add an entry to
`policy/pod-security-exceptions.yaml` with the reason.
