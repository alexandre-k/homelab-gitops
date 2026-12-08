# Status

_Last updated: 2026-12-08_

## PR automation & deployment controls

| Component | State | Needs from you |
|---|---|---|
| Renovate squash auto-merge (`renovate.json`, `.github/workflows/renovate-automerge.yml`) | ✅ implemented | repo settings: allow auto-merge, let Actions approve PRs, required checks incl. `freeze-gate` ([01 § 4](docs/01-getting-started-and-gitops-basics.md#4-repository-settings)) |
| Matrix PR notifications (`.github/workflows/matrix-pr-notify.yml`) | ✅ implemented, idle until configured | `#homelab-prs` room + bot + GitHub secrets ([01 § 1–2](docs/01-getting-started-and-gitops-basics.md#setup-matrix-pr-room--chat-controls-one-time)) |
| Matrix `!merge` / `!emergency-stop` / `!resume` (sec-sentinel `/sync` listener) | ✅ implemented, about +2 MB RSS (≈3 MB total) | `MATRIX_*` + `GH_CONTROL_TOKEN` in `apps/security/sec-sentinel-secrets.sops.yaml` (placeholders `REPLACE_ME` = disabled) |
| Hermes tools `approve_pr` / `emergency_stop` / `resume_deployments` | ✅ via the sec-sentinel MCP server + skill | — |
| CLI `just merge-pr` / `just emergency-stop` / `just resume-deployments` (`scripts/deploy-control.sh`) | ✅ | `gh auth login`, kubectl context |
| *Emergency control* workflow (`.github/workflows/emergency-control.yml`) | ✅ | `GH_CONTROL_TOKEN` repository secret |
| sec-sentinel image | ⏳ must be built once | push to `main` runs `build-sec-sentinel.yaml`, which pins the digest |

Known limitations:
- The command room must be **unencrypted** (no E2EE in the bot, by design).
- Merges made with `GITHUB_TOKEN` don't trigger push workflows. Set `GH_CONTROL_TOKEN` so
  auto-merges run with the PAT.
- `actionlint` hasn't been run on the workflows yet. They pass structural checks, SHA
  pinning and shellcheck of every `run:` block.
