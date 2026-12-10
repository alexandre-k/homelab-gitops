# Operations

Everything in the cluster is declared in Git and reconciled by Flux. Every
operational task is one `just` recipe (local) or one GitHub Actions
`workflow_dispatch` (remote), and both call the same scripts in `scripts/`.

| Task | Local | Remote |
|---|---|---|
| Add / remove a public domain | edit `apps/cloudflare/helmrelease.yaml` | PR |
| Rotate all rotatable credentials | `just rotate-secrets` | **Rotate secrets** workflow |
| Rotate one credential | `just rotate-secret <group>` | **Rotate secrets**, `groups=<group>` |
| Bootstrap / re-converge a node | `just bootstrap` | n/a |
| CVE patch + rotation | `just incident-patch` | **Incident — security patch & rotate** |
| Validate before pushing | `just validate` | runs on every PR |
| Health gate | `just health 600` | part of the workflows |

Tools needed locally: `just`, `sops`, `kubectl`, `flux`, `yq`, `jq`, `python3` with PyYAML,
and for `just validate` also `kustomize`, `kubeconform`, `helm`, `shellcheck`, `flux-local`.

---

## (a) Add or remove a Cloudflare domain

**The only file to edit:** `apps/cloudflare/helmrelease.yaml`, list `spec.values.routes`.

```yaml
    routes:
      - hostname: notes.packetwraith.site                     # add
        service: http://notes.notes.svc.cluster.local:8080
```

Commit, open a PR (CI renders the change and validates it), merge. Within about a minute:

1. `charts/cloudflare-tunnel` re-renders the cloudflared `config.yaml`. The config
   checksum changes, so the two connectors roll one at a time with no tunnel downtime.
2. The same chart re-renders the `DNSEndpoint`. **external-dns**
   (`infrastructure/external-dns`) creates a proxied CNAME
   `notes.packetwraith.site → <tunnel-id>.cfargotunnel.com` plus a TXT ownership record.

**Removing** a hostname from the list removes the ingress rule, and external-dns
(`policy: sync`) deletes the CNAME and its TXT record. Records external-dns did not
create (MX, apex, anything hand-made) are never touched. Deleting the whole HelmRelease
cleans up the same way, through Helm uninstall and Flux `prune: true`.

Guardrails at render time: duplicate hostnames, hostnames outside `dns.zone` and
routes without a `service` fail the Helm render, so nothing half-applied reaches the cluster.
Set `dns: false` on a route to skip DNS for it (tunnel rule only).

```bash
just domains                       # what is exposed right now
kubectl -n external-dns logs deploy/external-dns --tail=50
```

### One-time setup

1. Create a Cloudflare API token with **Zone › Zone › Read** and **Zone › DNS › Edit** on
   `packetwraith.site`, then store it:
   `just rotate-secret cloudflare-dns-token --manual`.
   Note the token's id: it goes in `CF_DNS_TOKEN_ID` (in `.env` locally, as a repo variable in Actions).
2. Records created earlier by `cloudflared tunnel route dns` have no ownership TXT record,
   so external-dns won't adopt them. Hand them over once with
   `CLOUDFLARE_API_TOKEN=… just cf-adopt-dns`. Each host is deleted and then recreated by
   external-dns, so expect about one minute of downtime per host.

---

## (b) Rotate keys in one command / one click

The architecture is **SOPS + age** (secrets encrypted in Git, decrypted by Flux) plus
**Stakater Reloader** (`autoReloadAll`, annotations strategy). Any workload that mounts or
`envFrom`s a Secret/ConfigMap gets a rolling restart when its content changes.

The registry `scripts/rotation.yaml` lists every credential as a **group**. A group
writes the same new value to every place it lives (for example the `immich` role
password goes to both `apps/postgresql/immich-db-role.sops.yaml` and
`apps/immich/immich-db-secret.sops.yaml`), so the two sides can't drift. CI fails if a
SOPS file contains a key the registry doesn't cover.

```bash
just secrets                           # list groups (auto / manual / never)
just rotate-secrets                    # rotate every `auto` group → commit → push → verify
just rotate-secret immich-db grafana-admin
just rotate-secret hermes-telegram-token --manual    # third-party key: prompts (hidden input)
just rotate-secret vaultwarden-admin --dry-run
```

`rotate.py` changes values with `sops set --value-stdin`, so plaintext never touches
the disk or the process list. It commits without values, pushes, then **verifies**:
it waits until Flux has applied that commit, runs `kubectl rollout status` on every
workload that references a rotated Secret, and runs `post_apply` hooks (for example
`grafana cli admin reset-admin-password`, because Grafana keeps its own copy of the
password).

| Generator | Groups | What happens |
|---|---|---|
| `random` | DB roles, bitcoind RPC, Grafana, Vaultwarden admin, Hermes dashboard, Forgejo | 32–64 chars from `secrets` (CSPRNG) |
| `cloudflare-tunnel` | `cloudflare-tunnel` | new 32-byte TunnelSecret set through the Cloudflare API, new `credentials.json` written in the same step |
| `cloudflare-token` | `cloudflare-dns-token` | external-dns token rolled through the Cloudflare API |
| `manual` | Telegram, Matrix, email, Firebase SA, barkd, postmoogle | prompt locally; in Actions, the `ROTATE_MANUAL_VALUE` secret |
| `never` | `postmoogle-data-secret` | refused (rotating it would destroy stored data) |

Cloudflare groups need `CLOUDFLARE_API_TOKEN` (a *rotator* token with **Account ›
Cloudflare Tunnel › Edit** and **User › API Tokens › Edit**) and `CF_DNS_TOKEN_ID`.
Without them those groups are skipped and reported, and everything else still rotates.

**Remote (one click):** Actions → *Rotate secrets* → Run workflow. Inputs: `groups`
(`all` or names), `manual`, `mode` (`push` or `pull-request`). For a manual key, run
`gh secret set ROTATE_MANUAL_VALUE` first, then dispatch with `manual: true`. The
value is deliberately not a workflow input, because inputs are stored in plaintext in
the run's event payload. Repo setup: secrets `SOPS_AGE_KEY` and `CLOUDFLARE_ROTATOR_TOKEN`,
variables `CF_DNS_TOKEN_ID` and optionally `CLUSTER_RUNNER_LABELS`. The verify job only
runs if a self-hosted runner can reach the cluster; otherwise run `just health` afterwards.

---

## (c) Bootstrap a blank k3s node

```bash
export AGE_KEY_FILE=~/.config/sops/age/keys.txt   # the key behind .sops.yaml's recipient
export FLUX_SSH_KEY=~/.ssh/homelab-gitops-deploy  # read-only deploy key (first run only)
just bootstrap
```

`scripts/bootstrap.sh` is **idempotent**. Every step converges to the desired state
and is a no-op when already there, so you can re-run it at any time:

1. installs k3s if absent (`K3S_VERSION`). On NixOS it stops and asks you to enable
   `services.k3s` declaratively. `SKIP_K3S=1` for existing or remote clusters.
2. installs the `flux` CLI version that matches `gotk-components.yaml`.
3. checks that the age key matches `.sops.yaml`, then applies `flux-system/sops-age`.
4. applies the committed Flux controllers and `gotk-sync.yaml`, plus Git credentials.
   It does **not** run `flux bootstrap`, so nothing is pushed to the repo.
5. reconciles `flux-system → app-data-storage → infrastructure → infrastructure-config → apps` and
   exits only when `scripts/health-check.sh` passes.

Layering (`clusters/prod/`): `app-data-storage` (the `app-data` StorageClass; which
backend is set per cluster there) → `infrastructure` (controllers + CRDs: cert-manager,
CloudNativePG, external-dns, Reloader) → `infrastructure-config` (ClusterIssuers and
other CRs that need those CRDs) → `apps`. Every layer has `prune: true` and `wait: true`.

Not in Git, by design: the age private key and the Flux deploy key. App data folders
under `/external/app-data` are created on demand by the `app-data` StorageClass; only
the disk itself must be mounted before k3s starts (`infrastructure/app-data-storage/README.md`).

---

## (d) Emergency CVE patch + key rotation

```bash
just incident-patch
```
or Actions → **Incident — security patch & rotate**.

1. **Merge security fixes.** Renovate raises CVE PRs immediately, labelled `security`
   (`vulnerabilityAlerts` + OSV, no schedule, no grouping, no minimum release age).
   Green ones get merged. Images are digest-pinned (`tag@sha256:…`), so the merged
   digest is exactly what runs.
2. **Rotate** every `auto` credential (`rotate.py rotate --all`).
3. **Force reconciliation.** `scripts/flux-force-reconcile.sh` re-fetches every
   Git/Helm/OCI/image source, reconciles each Kustomization layer in order, and sets
   `reconcile.fluxcd.io/forceAt` on every HelmRelease (a forced upgrade even when the
   chart version didn't change).
4. **Verify**: Reloader rollouts of the rotated secrets, then
   `scripts/health-check.sh`, which fails unless every Flux object is Ready, every
   Deployment/StatefulSet/DaemonSet is fully rolled out, and no pod is
   CrashLooping/Pending/unready.

Partial runs: `MERGE_SECURITY_PRS=0 just incident-patch`, `SKIP_ROTATION=1 just incident-patch`.

If something degrades: `flux get all -A --status-selector ready=false`,
`flux logs --level=error`, then `git revert` the offending commit. Flux rolls back the
same way it rolled forward.
