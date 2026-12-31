# 06 · Incident response & recovery

> Part of the [docs series](README.md).

## Emergency stop & merge controls

One action, four entry points. Use whichever you can reach first. All of them share the
same state (Flux `spec.suspend` + the annotation
`sec-sentinel.homelab.dev/suspended-by-emergency-stop`, plus the GitHub variable
`EMERGENCY_FREEZE`), so you can stop from your phone and resume from the laptop.

| | Stop everything | Stop + isolate an app | Resume | Merge PR 42 |
|---|---|---|---|---|
| **Matrix** `#homelab-prs` | `!emergency-stop` | `!emergency-stop qa-demo/demo` | `!resume` | `!merge 42` |
| **Hermes** (Telegram/Matrix DM) | "stop all deployments" → `emergency_stop` | "…and isolate demo" → `emergency_stop(app_name)` | "incident over, resume" → `resume_deployments` | "merge PR 42" → `approve_pr` (asks first) |
| **CLI** (kubectl + gh) | `just emergency-stop` | `just emergency-stop qa-demo/demo` | `just resume-deployments` | `just merge-pr 42` |
| **GitHub** | Actions → *Emergency control* → `emergency-stop` | same, `app_name` = `qa-demo/demo` | → `resume` | → `merge`, `pr_number` 42 |

### What a stop does
1. Every Flux **Kustomization and HelmRelease** gets `spec.suspend: true`, so no commit,
   chart or image change deploys. Running workloads keep running.
2. **`EMERGENCY_FREEZE=true`** on GitHub: `renovate-automerge.yml` stops enabling
   auto-merge, the `freeze-gate` check fails, and auto-merge is **disabled on every open PR**.
3. With an app: a deny-all **NetworkPolicy** (`sec-sentinel-quarantine-<name>`), then
   **scale to 0** with Flux paused for that object. Protected namespaces (kube-system,
   flux-system, security, monitoring, cloudflare, …) are refused.
4. A summary is posted to `#homelab-prs`.

The GitHub path needs no inbound access to the homelab: the workflow sets the variables
with `GH_CONTROL_TOKEN`, and sec-sentinel polls them every 30 s and applies the stop or
quarantine itself. A stop takes effect within about 30 s. A GitHub outage never *resumes*
anything; the watcher only acts on changes. If a self-hosted runner is configured
(`CLUSTER_RUNNER_LABELS`), the workflow also acts on the cluster directly.

### What resume does, and doesn't
- `EMERGENCY_FREEZE=false`, then it resumes **only the objects the stop suspended** and
  requests an immediate reconcile. Anything you had suspended on purpose stays suspended.
- **Quarantined apps stay isolated.** Release them deliberately after investigating:
  `just release <ns> <deployment>` (or Hermes `release_quarantine`).
- Renovate PRs whose auto-merge was disabled get it back on Renovate's next push. To merge
  one now, use `!merge <n>`.

### `!merge` semantics
- Approves the PR (skipped if the token owner authored it), then squash-merges it.
- If checks are **still running**, it enables auto-merge and GitHub merges once they pass.
- If checks **failed**, or the **freeze is active**, it refuses. `--force` overrides
  (in the CLI this is `gh pr merge --admin`).
- Merging deploys through Flux (unless suspended). The Matrix room gets the 🟣 merged message.

### Typical incident flow
1. `!emergency-stop` (add the app if one is misbehaving).
2. Investigate: `!pulse`, `just sec-inspect <ns> <pod>`, `just health`, Grafana/Loki.
3. Fix forward: revert or patch in a PR and `!merge <n> --force`. Merging is still possible
   while frozen, and Flux applies it after resume.
4. `!resume`, then `just health 300` (waits up to 5 min for everything to be Ready).
5. `just release <ns> <app>` once the app is known to be clean.

### When things are broken
| Symptom | Do |
|---|---|
| sec-sentinel down, so Matrix/Hermes don't respond | `just emergency-stop` (talks to the API server + GitHub directly) |
| No kubectl access (away from home) | GitHub *Emergency control* workflow; applies within 30 s if sec-sentinel runs |
| Matrix room silent after `!help` | `kubectl -n security logs deploy/sec-sentinel \| grep matrix`; check that the room is unencrypted, the bot joined, and your user ID is in `MATRIX_ALLOWED_USERS` |
| "GH_CONTROL_TOKEN not configured" | step 3 in [01 · setup](01-getting-started-and-gitops-basics.md#3-create-gh_control_token) |
| `!merge` → HTTP 403/422 | token lacks *Pull requests: RW* / *Contents: RW*, or auto-merge isn't allowed in repo settings |
| GitHub and other sites drop out across the house | Grafana → *Home line: IPv4 connections*. A tunnel refusing at once is full: the app that opened the most connections is on the same page. No answer at all means the line is down |
| Freeze won't clear | `gh variable set EMERGENCY_FREEZE --body false`, then `just resume-deployments` |

### Credentials
| Secret | Lives in | Rotate |
|---|---|---|
| `GH_CONTROL_TOKEN` | `apps/security/sec-sentinel-secrets.sops.yaml` + GitHub secret | `just rotate-secret gh-control-token`, then `gh secret set GH_CONTROL_TOKEN` |
| `MATRIX_ACCESS_TOKEN` (bot) | same file + GitHub secret | `just rotate-secret sec-sentinel-matrix-token`, then `gh secret set MATRIX_ACCESS_TOKEN` |
