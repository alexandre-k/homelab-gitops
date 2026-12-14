# Hermes Agent on k3s with Flux: llama.cpp, Telegram, Matrix, Signal

A reproducible, GitOps setup for [Hermes Agent](https://hermes-agent.nousresearch.com) running in k3s and managed by Flux (HelmRelease from a chart in this repo). It covers the local llama.cpp model, Telegram, Matrix, Signal, Japanese TTS, MCP servers, and every problem we hit along the way.

> **Status notes.** Some details below were verified against the live cluster, and some come from Hermes docs or recollection. Items marked **(unverified)** should be checked against your Hermes version.

---

## 1. Architecture

| Piece | Where it lives |
|---|---|
| Chart | `charts/hermes-agent/` |
| HelmRelease (values) | `apps/hermes-agent/helmrelease.yaml` |
| Secrets (SOPS + age) | `apps/hermes-agent/*-secret.sops.yaml` |
| Hermes data dir | PVC `hermes-agent-appdata` (StorageClass `app-data`) = `/external/app-data/hermes-agent`, mounted at `/opt/data` |
| Signal state | same volume, subfolder `signal-cli/`, mounted into the `signal-cli` sidecar |
| Model server | llama.cpp on the LAN (`http://192.168.8.176:8080/v1`) |

Rules that keep it reproducible:

- Everything that can be declared goes in git: values, chart, encrypted secrets.
- `managedConfig: true` rewrites `config.yaml` from Helm values on **every pod start**. Edits made in the dashboard or inside the pod to `config.yaml` are lost. Put settings in the HelmRelease.
- The only things that can't be generated from git are runtime state in `/opt/data`: the Signal device link, MCP OAuth tokens, and (if enabled) Matrix E2EE keys. Treat `/opt/data` as backed-up app data.

---

## 2. Prerequisites: disk permissions (do this first)

The Hermes container runs as uid/gid **10000** (the first log lines say: `Fixing ownership of /opt/data (targeted) to hermes (10000)`).

The `app-data` StorageClass creates `/external/app-data/hermes-agent` owned by 10000 if it is missing. The volume keeps `volumeType: hostPath` (it predates the StorageClass), and hostPath volumes ignore `fsGroup`, so Kubernetes never fixes ownership of what is already inside. And when a `subPath` directory doesn't exist yet, the kubelet creates it as `root:root`. Result: non-root containers fail with `Permission denied`, root ones work.

```sh
sudo mkdir -p /external/app-data/hermes-agent/signal-cli
sudo chown -R 10000:10000 /external/app-data/hermes-agent
```

Symptoms of wrong ownership:

```
PermissionError: [Errno 13] Permission denied: '/opt/data/installs/.../facts.json'
hermes: install state is not writable by this user (/opt/data/installs/.../.recovery.lock)
Could not back up /opt/data/config.yaml ...: Permission denied
```

A uid of `1000` (which an earlier example in these notes used) is **wrong** for this image. Use 10000.

Other disk gotchas:

- `chown` only works on ext4, xfs, btrfs, and similar. On NTFS/exFAT use `uid=`/`gid=` mount options in `/etc/fstab`.
- Make sure the external disk is mounted **before** k3s starts, or pods write into an empty directory on the root disk.
- New apps should use a PVC on the `app-data` StorageClass with the default `local` volume type and `securityContext.fsGroup`, which removes the per-app chown work (`infrastructure/app-data-storage/README.md`).

---

## 3. Model: llama.cpp

Hermes supports OpenAI-compatible servers through `provider: custom` (aliases like `llamacpp` also work; `llama-cpp` does **not**).

```yaml
config:
  model:
    default: qwen2.5-3b-Q4_K_M
    provider: custom
    base_url: http://192.168.8.176:8080/v1
    api_key: sk-no-key-required
    context_length: 65536
```

Gotchas:

- This chart's `deployment.yaml` **requires `config.model.base_url`** and fails rendering without it (`config.model.base_url is required`). The `custom_providers:` list form does not satisfy it.
- A `providers:` block under `model:` or a `type: openai` key is not part of the documented schema.
- Without `context_length`, Hermes logs `Could not determine context length ... falling back to 256,000 tokens`. Set it to what llama-server's `-c` actually allows.
- llama-server needs `--host 0.0.0.0` to be reachable from the pod, and `--jinja` for tool calling. Small models (3B) handle tools poorly.
- Check reachability from the pod: `kubectl exec -n hermes-agent deploy/hermes-agent -c hermes-agent -- python3 -c "import urllib.request;print(urllib.request.urlopen('http://192.168.8.176:8080/v1/models').read()[:200])"`

---

## 4. Flux/Helm gotchas that hide your changes

**A failed upgrade silently rolls back.** With `upgrade.remediation.retries: 3`, a failing upgrade is followed by `Rollback to N`, so your latest values never run. If something "isn't applied", check:

```sh
flux get hr hermes-agent -n hermes-agent
helm history hermes-agent -n hermes-agent
kubectl describe helmrelease hermes-agent -n hermes-agent | tail -30
```

Errors we hit:

| Error | Cause |
|---|---|
| `config.model.base_url is required` | see Model section |
| `.spec.template.metadata.signal-link: field not declared in schema` | a custom key was placed directly under `metadata:`. It must be under `metadata.annotations:` |
| `timeout waiting for Deployment ... InProgress` | the pod never became Ready (here: the `signal-cli` sidecar crash-looping with no linked account) |

Validate before pushing:

```sh
helm template hermes-agent ./charts/hermes-agent -f values.yaml | kubectl apply --dry-run=server -f - -n hermes-agent
```

**Don't put interactive steps in a Helm-managed resource.** A Job inside the chart is part of the release. If it fails or doesn't finish inside Helm's wait timeout, the whole upgrade fails and rolls back (taking the Job and its logs with it). Put one-off Jobs in the Flux Kustomization instead (see Signal).

---

## 5. Secrets and environment

Secrets are SOPS-encrypted and attached with `extraEnvFrom`:

```yaml
extraEnvFrom:
  - secretRef: { name: hermes-agent-telegram }
  - secretRef: { name: hermes-agent-matrix }
  - secretRef: { name: hermes-agent-signal }
```

Encrypt with `sops -e -i file.sops.yaml` and list each file in the app's `kustomization.yaml`.

Gotchas:

- **Env only loads at pod start.** Changing a Secret requires `kubectl rollout restart -n hermes-agent deploy/hermes-agent`.
- **Verify what the pod sees**: `kubectl exec -n hermes-agent deploy/hermes-agent -c hermes-agent -- env | grep -i -E 'matrix|signal|telegram'` (this redacts nothing, so don't paste the output anywhere).
- **A stale `/opt/data/.env`** persists on the hostPath and can contain values from an earlier `hermes gateway setup` run or from the dashboard. We hit a scheme-less `MATRIX_HOMESERVER=matrix.packetwraith.site` there that caused `InvalidUrlClientError: /matrix.packetwraith.site/_matrix/...`. Check: `kubectl exec ... -- grep -n -i matrix /opt/data/.env` and delete stale lines.
- **Empty chart values can shadow secrets.** Explicit container `env:` entries beat `envFrom`. If the chart renders `SIGNAL_ACCOUNT=""` from empty values, it overrides your secret. Remove empty `account:` / `allowedUsers:` keys from the HelmRelease when the secret provides them.
- The dashboard's "Configure" forms write to the runtime env file on disk, outside git. Prefer secrets.
- Never paste real tokens into chats or logs. Rotate any that leaked.

---

## 6. Telegram

1. Create a bot with @BotFather and get the token.
2. Get your numeric user ID from @userinfobot.
3. Secret:

```yaml
apiVersion: v1
kind: Secret
metadata:
  name: hermes-agent-telegram
  namespace: hermes-agent
type: Opaque
stringData:
  TELEGRAM_BOT_TOKEN: "<token>"
```

4. Values:

```yaml
telegram:
  enabled: true
  allowedUsers:
    - "<your numeric id>"
```

Logs show `[Telegram] Connected to Telegram (polling mode)` when it works. Only allowed users can instruct the agent.

---

## 7. Matrix (Continuwuity homeserver)

### Bot account and token

Create `@hermes` on the homeserver (on Continuwuity via the admin room, e.g. `!admin users create-user hermes`; **(unverified)**, check `!admin users help`).

**Get the token from the login API, not from a client app.** A token copied from SchildiChat Next/Element is tied to that client session. It can expire or be invalidated, and it returned `M_UNKNOWN_TOKEN` for us.

```sh
read -rsp 'hermes password: ' PW; echo
curl -s -XPOST https://matrix.example.org/_matrix/client/v3/login \
  -H 'Content-Type: application/json' \
  -d "{\"type\":\"m.login.password\",\"identifier\":{\"type\":\"m.id.user\",\"user\":\"hermes\"},\"password\":\"$PW\",\"initial_device_display_name\":\"hermes-agent\"}"
unset PW

# verify before touching the cluster
curl -s -H "Authorization: Bearer <token>" https://matrix.example.org/_matrix/client/v3/account/whoami
```

Never log that session out afterwards, which would kill the token.

### Secret

```yaml
apiVersion: v1
kind: Secret
metadata:
  name: hermes-agent-matrix
  namespace: hermes-agent
type: Opaque
stringData:
  MATRIX_HOMESERVER: https://matrix.example.org   # must include https://
  MATRIX_USER_ID: '@hermes:matrix.example.org'
  MATRIX_ACCESS_TOKEN: '<token from /login>'
  MATRIX_ALLOWED_USERS: '@you:matrix.example.org'
  # MATRIX_REQUIRE_MENTION: 'false'   # answer all room messages without @mention
```

And in values: `matrix: { enabled: true }`.

### Error decoder

| Log message | Meaning |
|---|---|
| `InvalidUrlClientError: /host/_matrix/...` | `MATRIX_HOMESERVER` has no scheme, or a stale `.env` value wins |
| `Invalid token` / `M_UNKNOWN_TOKEN` | dead or client-copied token, mint a new one via `/login` |
| `dropping encrypted messages ... no E2EE decryptor` | the room is encrypted and `MATRIX_E2EE_MODE` is `off` (the default); set it to `optional` |

### Encrypted rooms

Element-family clients create encrypted DMs by default. With E2EE off (the adapter's default), Hermes reports "connected" but drops every message in those rooms with `no E2EE decryptor`.

The stock image already ships everything E2EE needs: `mautrix[encryption]`, `python-olm`, `asyncpg`, `aiosqlite` and `libolm` (checked in upstream's Dockerfile and `pyproject.toml`, both the 2026.9 releases and v1.0.x). So it only has to be switched on, which `apps/hermes-agent/helmrelease.yaml` does through `extraEnv`:

```yaml
extraEnv:
  - name: MATRIX_E2EE_MODE                 # off | optional | required
    value: optional
  - name: MATRIX_RECOVERY_KEY_OUTPUT_FILE  # where a bootstrapped recovery key is written once (0600)
    value: /opt/data/matrix-recovery-key
```

- The Olm/Megolm keys live in `/opt/data/platforms/matrix/store`. Back it up with the rest of `/opt/data`; losing it means a new device and messages sent before that can't be decrypted.
- The device is the one bound to `MATRIX_ACCESS_TOKEN`. Mint a new token and you get a new device. Never run two pods with the same token.
- If Hermes logs `bootstrapped cross-signing ... written to /opt/data/matrix-recovery-key`, copy that key into the `hermes-agent-matrix` Secret as `MATRIX_RECOVERY_KEY` and delete the file.
- Your client may show Hermes's session as unverified. Verify it from Element (or turn off "never send encrypted messages to unverified sessions") so your client shares room keys with it.
- Messages sent before Hermes's device joined the room stay undecryptable. Send a new message after the pod restarts.
- Check: `kubectl -n hermes-agent logs deploy/hermes-agent -c hermes-agent | grep -i -E 'e2ee|olm|crypto'`.

If E2EE still won't start, fall back to an unencrypted room:

- **SchildiChat Next / Element X can't create unencrypted private rooms.** Create the room with the bot's token via the API (a plain `createRoom` has no encryption event):

```sh
read -rsp 'hermes token: ' TOKEN; echo
curl -s -XPOST https://matrix.example.org/_matrix/client/v3/createRoom \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"name":"Hermes","preset":"trusted_private_chat","is_direct":true,"invite":["@you:matrix.example.org"]}'
unset TOKEN
```

- Or create the room in Element Web with the encryption toggle off. Encryption can't be turned off afterwards.

### Behavior

- DMs: the bot answers every message.
- Rooms: the bot answers only when @mentioned unless `MATRIX_REQUIRE_MENTION=false` or the room is in `MATRIX_FREE_RESPONSE_ROOMS`.
- Invites are auto-accepted. Only users in `MATRIX_ALLOWED_USERS` get answers (use full `@user:server` IDs).

---

## 8. Signal

Hermes talks to a `signal-cli` daemon (HTTP mode) running as a **sidecar** container. The sidecar image here is `registry.gitlab.com/packaging/signal-cli/signal-cli-native:latest` (pin a version or digest for reproducibility).

### Values

```yaml
signal:
  enabled: true
  sidecar:
    enabled: true
```

(Leave `account:` and `allowedUsers:` out. They come from the secret, see the shadowing gotcha above.)

### Secret

```yaml
apiVersion: v1
kind: Secret
metadata:
  name: hermes-agent-signal
  namespace: hermes-agent
type: Opaque
stringData:
  SIGNAL_ACCOUNT: '+81XXXXXXXXXX'            # E.164 with +
  SIGNAL_ALLOWED_USERS: '+81XXXXXXXXXX'
  SIGNAL_GROUP_ALLOWED_USERS: '<group id>'   # optional, see below
```

Without allowlists the gateway denies everyone by default.

### Sidecar spec (in `deployment.yaml`)

The sidecar must use the same uid as the data dir and point at the data path explicitly:

```yaml
- name: signal-cli
  image: "{{ .Values.signal.sidecar.image.repository }}:{{ .Values.signal.sidecar.image.tag }}"
  imagePullPolicy: {{ .Values.signal.sidecar.image.pullPolicy }}
  securityContext:
    runAsUser: 10000
    runAsGroup: 10000
  args:
    - --config
    - /var/lib/signal-cli
    - daemon
    - --http
    - {{ printf "0.0.0.0:%d" (int .Values.signal.sidecar.port) | quote }}
```

The failure we hit, `Failed to read local accounts list`, was permissions on the data dir and a missing `--config`.

### Crash-loop trap

If no Signal account is linked, the daemon exits, the pod never becomes Ready, Helm times out, and Flux **rolls back your whole release**. Link the account **first** (or disable `signal.enabled` while you do).

### Linking the account (one-time, needs a phone)

Linking can't be generated from git. The result is a credential stored in `signal-cli/`. Do it with a Job **in the Flux Kustomization, outside the Helm chart**.

`apps/hermes-agent/signal-link-job.yaml`:

```yaml
apiVersion: batch/v1
kind: Job
metadata:
  name: hermes-signal-link
  namespace: hermes-agent
spec:
  backoffLimit: 0
  ttlSecondsAfterFinished: 3600
  template:
    spec:
      restartPolicy: Never
      containers:
        - name: link
          image: registry.gitlab.com/packaging/signal-cli/signal-cli-native:latest
          securityContext:
            runAsUser: 10000
            runAsGroup: 10000
          args: ["--config", "/var/lib/signal-cli", "link", "-n", "hermes"]
          volumeMounts:
            - name: data
              mountPath: /var/lib/signal-cli
              subPath: signal-cli
      volumes:
        - name: data
          persistentVolumeClaim:
            claimName: hermes-agent-appdata
```

Keep it **commented out** in `kustomization.yaml` normally. To link:

1. Uncomment it, commit, push, reconcile (`flux reconcile kustomization apps -n flux-system --with-source`).
2. Stream the log: `kubectl logs -f job/hermes-signal-link -n hermes-agent`. It prints `sgnl://linkdevice?...`.
3. Turn it into a QR immediately and scan it in Signal (Settings → Linked devices → Link new device):

```sh
qrencode -t ansiutf8 'sgnl://linkdevice?uuid=...&pub_key=...&capabilities=...'
```

Quote the whole URI in single quotes, or `&` truncates it.
4. Re-comment the Job, commit, push.
5. `kubectl rollout restart -n hermes-agent deploy/hermes-agent` (the daemon only loads accounts at startup).

**"Network error" while scanning** usually means the URI is stale: the link process that printed it already exited or timed out. Each run prints a new URI, and you need to scan within a minute or two. Otherwise test egress to `chat.signal.org:443` from the pod.

### Verify

"Connected" in the dashboard only means Hermes reached the daemon, **even with zero accounts linked**. Check for real:

```sh
kubectl exec -n hermes-agent deploy/hermes-agent -c hermes-agent -- python3 -c "
import urllib.request, json
r = urllib.request.Request('http://127.0.0.1:8080/api/v1/rpc',
    data=json.dumps({'jsonrpc':'2.0','method':'listAccounts','id':1}).encode(),
    headers={'Content-Type':'application/json'})
print(urllib.request.urlopen(r).read().decode())"
```

`Method requires valid account parameter` on other calls means no linked account yet. Also confirm "hermes" appears under Signal → Linked devices.

### Groups

- `SIGNAL_GROUP_ALLOWED_USERS` needs the group's **internal group ID**, not the `signal.group/#...` invite link string (that's the link's credential, a different value).
- Get it:

```sh
kubectl exec -n hermes-agent deploy/hermes-agent -c hermes-agent -- python3 -c "
import urllib.request, json, os
r = urllib.request.Request('http://127.0.0.1:8080/api/v1/rpc',
    data=json.dumps({'jsonrpc':'2.0','method':'listGroups','params':{'account':os.environ['SIGNAL_ACCOUNT']},'id':1}).encode(),
    headers={'Content-Type':'application/json'})
print(urllib.request.urlopen(r).read().decode())"
```

- Quote the ID in YAML (it can contain `=`, `+`, `/`). Don't use `*`.
- Turn off or reset the group invite link if you shared it anywhere.

### Isolation caveat

A linked device receives **everything your account receives**: all DMs and all groups. `SIGNAL_ALLOWED_USERS` and `SIGNAL_GROUP_ALLOWED_USERS` only decide which messages Hermes *answers*, not which it *sees*. For real isolation, register a **separate number** for the bot with `signal-cli register` / `verify` (captcha usually required) and add that number to the group. Never register your personal number this way, which logs out your phone.

Also: keep Signal's state in a directory mounted **only into the sidecar**, not the Hermes container, because Hermes has file and terminal tools and could read the account keys. The current layout shares one hostPath with a `signal-cli/` subfolder, so move it to a separate hostPath if that matters to you.

Free phone numbers: public "free SMS" sites are unsafe (shared, codes visible to everyone, often blocked). Practical options are Google Voice (US), Twilio (cheap, voice verification helps), or a prepaid SIM/eSIM that can receive SMS.

### Reproducibility of the link state

Snapshot `signal-cli/` into a SOPS secret and seed it with an init container only when the directory is empty. Sessions may need to re-establish after a restore **(unverified)**, and if a restore misbehaves, rerun the link Job. Keep `/opt/data` backed up.

---

## 9. Japanese TTS

Hermes' default TTS provider is Edge TTS (no API key, needs internet access to Microsoft).

```yaml
config:
  tts:
    provider: edge
    edge:
      voice: ja-JP-NanamiNeural   # or ja-JP-KeitaNeural
```

The exact `edge.voice` key name couldn't be confirmed from the truncated docs **(unverified)**. Check `tts.edge` in the Hermes TTS docs if it has no effect.

---

## 10. MCP servers

### OAuth servers

Remote servers with `auth: oauth` can't log in non-interactively:

```
OAuthNonInteractiveError: ... Run `hermes mcp login <name>` interactively first
```

Authorize each one you use, once:

```sh
kubectl exec -it -n hermes-agent deploy/hermes-agent -c hermes-agent -- hermes mcp login <name>
```

Open the printed URL in a browser. Tokens are cached in `/opt/data` and persist. Set `enabled: false` on servers you don't use, since each failing or idle server adds noise and memory use.

### YAML nesting

Keep these as **siblings directly under `config:`**: `mcp_servers`, `tts`, `plugins`, `platforms`. We had `plugins:` accidentally nested under `tts.edge`, and an empty `config:` key under an MCP entry rendered as `null`.

### Stdio servers (example: mercari-jp-mcp)

`msr2903/mercari-jp-mcp` is a **stdio** Python server (run with `uv run server.py`), not a Hermes plugin.

- **Don't use the dashboard's "Install from GitHub" plugin installer** for it. The installer tried to put its dependencies into Hermes's shared environment, and `mercari` pins `cffi==1.14.6`, which conflicts with Hermes's `cryptography`.
- Use an `mcp_servers` entry, which gets its own isolated `uv` environment **(unverified: stdio keys `command`/`args` in Hermes' `mcp_servers`)**:

```yaml
mercari-jp:
  command: uv
  args: ["--directory", "/opt/data/mcp/mercari-jp-mcp", "run", "server.py"]
  enabled: true
```

- Fetch source reproducibly with an init container, pinned to a full 40-char commit SHA (`git rev-parse origin/main` in a clone). Check that `uv` exists in the image and test `uv sync` in that directory. The old `cffi` may need a compiler if no wheel exists for the Python version.

---

## 11. "Your agent is running low on memory"

The container limit is 4Gi, and the image bundles Chromium. Each stdio MCP server runs inside the same container.

```sh
kubectl top pod -n hermes-agent --containers
kubectl get pod -n hermes-agent -l app.kubernetes.io/name=hermes-agent -o jsonpath='{.items[0].status.containerStatuses[*].lastState}'
```

`OOMKilled` means the limit was hit. Raise `resources.limits.memory` (e.g. 8Gi) if the node has RAM, and disable unused MCP servers.

---

## 12. Checklist for a fresh cluster

1. Prepare the data dir and `chown -R 10000:10000` it.
2. Commit the chart, HelmRelease, and SOPS secrets (Telegram, Matrix, Signal).
3. Leave Signal sidecar disabled, or link first (uncomment the link Job, scan, re-comment), then enable it.
4. Reconcile and confirm `helm history` shows `deployed`, not `failed`/rollback.
5. `kubectl get pods -n hermes-agent` shows `2/2 Running`.
6. Verify env (`env | grep`), the Matrix whoami token check, `listAccounts`, and `listGroups`.
7. Authorize needed MCP servers with `hermes mcp login`.
8. Test each channel: Telegram DM, Matrix unencrypted room, Signal Note to Self or group.

## Quick troubleshooting index

| Symptom | Likely cause | Section |
|---|---|---|
| Changes never apply | failed upgrade rolled back | 4 |
| `Permission denied` under `/opt/data` | wrong owner, needs 10000 | 2 |
| Matrix `InvalidUrlClientError` | missing `https://` or stale `.env` | 5, 7 |
| Matrix `Invalid token` | client-copied token | 7 |
| Matrix connected but silent | encrypted room / mention required | 7 |
| `signal-cli` crash-loop | no linked account or perms | 8 |
| Signal "Connected" but no replies | no account linked, or sender not allowed | 8 |
| QR "network error" | stale link URI | 8 |
| MCP OAuth warnings | not logged in yet | 10 |
| Memory warning | 4Gi limit, Chromium, many MCPs | 11 |
