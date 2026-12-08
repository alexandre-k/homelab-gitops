# 01 · Getting started & GitOps basics

> Part of the [docs series](README.md). Day-2 commands: [`README.md`](../README.md) cheat sheet.

## How a change reaches the cluster

```
edit YAML → PR → CI (validate.yaml, renovate-automerge.yml/freeze-gate) → merge to main
          → Flux pulls main → infrastructure → infrastructure-config → apps
```

- **Never `kubectl apply`** what lives in Git: Flux reverts it (and `prune: true` deletes
  what Git no longer lists).
- `just validate` runs the same checks as CI locally (kustomize + kubeconform, Helm
  render, SOPS encryption + rotation registry, flux-local, shellcheck).
- `just reconcile` makes Flux pull now instead of waiting for its interval; `just health`
  shows anything not Ready.

## Pull requests, Renovate & the Matrix PR room

Dependency updates come from Renovate (`renovate.json`) and merge **by themselves**:

| Step | Where |
|---|---|
| Renovate opens a PR (security fixes immediately, the rest grouped weekly) | `renovate.json` |
| `renovate-automerge.yml` approves it and enables GitHub **squash auto-merge**. Only PRs Renovate marks `Automerge: Enabled`: database and Flux updates still wait for you | `.github/workflows/renovate-automerge.yml` |
| GitHub merges it the moment every **required check** is green | branch protection (see setup step 4) |
| `#homelab-prs` gets 🟢 opened / 🚨 security / ⚡ auto-merged / 🟣 merged / 🔴 closed messages | `.github/workflows/matrix-pr-notify.yml` |
| Flux deploys `main` | `clusters/prod` |

If anything looks wrong, send `!emergency-stop` in the room (or run `just emergency-stop`).
Everything halts until `!resume`. See [06 · Incident response](06-incident-response-and-recovery.md#emergency-stop--merge-controls).

## Setup: Matrix PR room + chat controls (one time)

### 1. Create `#homelab-prs` in the Homelab Space
1. In Element: open the **Homelab** Space, then **+** → **New room**. Name it `homelab-prs`
   and make it **private, invite only**.
2. **Turn encryption off** (Room settings → Security & Privacy, before anyone joins):
   the bot reads commands without an E2EE stack, which keeps it at about 2 MB of RAM.
   Don't post secrets in this room.
3. Room settings → Advanced → copy the **Internal room ID** (`!AbCdEf…:your.server`).

### 2. Create the bot user
1. Register a dedicated user, e.g. `@homelab-bot:your.server`. Continuwuity:
   `kubectl -n matrix exec -it statefulset/continuwuity -- sh` (admin commands), or register through Element while
   registration is temporarily open.
2. Invite it to `#homelab-prs` **only**. sec-sentinel joins that one room on start, and only
   listens there.
3. Mint an access token (log in once, then copy *Settings → Help & About → Access token*),
   or use the API:
   ```bash
   curl -s -XPOST https://matrix.your.server/_matrix/client/v3/login \
     -d '{"type":"m.login.password","identifier":{"type":"m.id.user","user":"homelab-bot"},"password":"…"}' | jq -r .access_token
   ```
4. Store the values in **both** places:
   - **Cluster** (sec-sentinel listener), encrypted with SOPS:
     ```bash
     sops apps/security/sec-sentinel-secrets.sops.yaml
     #   MATRIX_HOMESERVER_URL: http://continuwuity.matrix.svc.cluster.local:8008  (pre-filled, in-cluster)
     #   MATRIX_ROOM_ID:        "!AbCdEf…:your.server"
     #   MATRIX_ACCESS_TOKEN:   "syt_…"
     #   MATRIX_ALLOWED_USERS:  "@you:your.server"     (comma-separated; everyone else is ignored)
     ```
   - **GitHub** (PR notifications from Actions). Use the **public** homeserver URL here:
     ```bash
     gh secret set MATRIX_HOMESERVER_URL --body https://matrix.your.server
     gh secret set MATRIX_ROOM_ID        --body '!AbCdEf…:your.server'
     gh secret set MATRIX_ACCESS_TOKEN   # paste the token at the prompt
     ```
   Until these exist, `matrix-pr-notify.yml` logs a notice and passes. PRs are never blocked.

### 3. Create `GH_CONTROL_TOKEN`
GitHub → Settings → Developer settings → **Fine-grained tokens** → *Generate*:
- Repository access: **only** `homelab-gitops`
- Permissions: **Pull requests: Read & Write**, **Contents: Read & Write**,
  **Variables: Read & Write** (Metadata: Read is added automatically). Nothing else.
- Expiry: 90 days or less. `just rotate-secret gh-control-token` replaces it.

```bash
sops apps/security/sec-sentinel-secrets.sops.yaml   # GH_CONTROL_TOKEN: "github_pat_…"
gh secret set GH_CONTROL_TOKEN                       # for emergency-control.yml + auto-merge
```

### 4. Repository settings
- **Settings → Actions → General**: enable *Allow GitHub Actions to create and approve pull
  requests* (Renovate PR approval).
- **Settings → General**: enable *Allow auto-merge* and *Allow squash merging*.
- **Branch protection / ruleset for `main`**: *Require status checks to pass*. Add
  `validate`, `freeze-gate` and, if you use them, `gitleaks` / `scan`. `freeze-gate`
  makes an active freeze block merges even on PRs whose auto-merge was enabled earlier.
- **Settings → Secrets and variables → Actions → Variables**: create `EMERGENCY_FREEZE`
  with the value `false`. The tools create it on first use if it's missing.

Commit and push. Flux restarts sec-sentinel (Reloader), and the room shows nothing until
you type `!help`.

## Chat command quick reference

| In `#homelab-prs` | Same as | Does |
|---|---|---|
| `!merge 42` / `!approve #42` | `just merge-pr 42`, Hermes `approve_pr`, *Emergency control* workflow → merge | approve + squash-merge; if CI is still running, enables auto-merge; refuses on failed checks or an active freeze |
| `!merge 42 --force` | `just merge-pr 42 --force` | merge even if checks failed or the freeze is on |
| `!emergency-stop [ns/app]` (`!stop`, `!freeze`) | `just emergency-stop [ns/app]`, Hermes `emergency_stop`, workflow → emergency-stop | suspend all Flux Kustomizations + HelmReleases, `EMERGENCY_FREEZE=true`, disable auto-merge on open PRs, optionally isolate + scale `app` to 0 |
| `!resume` | `just resume-deployments`, Hermes `resume_deployments`, workflow → resume | `EMERGENCY_FREEZE=false`, resume what the stop suspended |
| `!pulse` | `just sec-pulse 1` | security digest, last hour |
| `!help` | | list commands |

Commands from anyone not in `MATRIX_ALLOWED_USERS` are ignored silently. Commands sent while
sec-sentinel was down are **not** replayed when it comes back.
