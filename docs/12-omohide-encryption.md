# 12 · Omohide Poroporo: encrypting the photos in Google Drive

With this turned on, the family album (`apps/omohide-poroporo`) encrypts photos, videos and
its nightly database copies before they reach Google Drive, with a key that only you have.
This page is for setting it up and for changing the key. How it works is in the
[app's own guide](https://github.com/alexandre-k/omohide-poroporo/blob/main/docs/encryption.md).

> **If the key is lost, the photos are lost.** Nobody can bring them back. Part 1 makes sure
> there is a copy before anything uses the key.

| What | Where |
|---|---|
| The key | `DRIVE_ENCRYPTION_KEY` in `apps/omohide-poroporo/omohide-poroporo-secrets.sops.yaml`, and in your password manager |
| Its registry entry | `omohide-drive-encryption-key` in `scripts/rotation.yaml` |
| The switch | In the album, under 通知, for owners. It shows up once the server has a key |
| Flux Kustomization | `omohide-poroporo` (`clusters/prod/omohide-poroporo.yaml`) |

You need `sops` with this repo's key, [`age`](https://github.com/FiloSottile/age), `flux`,
`kubectl`, and a login to the album as an owner. Run everything from the top of this repo.

## Set it up

### 1. Make the key and save it

Make it **outside this repo**, which is public:

```bash
age-keygen -o ~/omohide-key.txt
```

This is a new key, only for the album. It is not the age key that SOPS uses, so leave that one
as it is.

Now put the whole content of `~/omohide-key.txt` into your password manager, **before you go
on**. Then print the public key, which starts with `age1` and is no secret. Note it down, you
will compare it twice:

```bash
age-keygen -y ~/omohide-key.txt
```

### 2. Give it to the album

```bash
sops apps/omohide-poroporo/omohide-poroporo-secrets.sops.yaml
```

Under `stringData`, add one line like the ones around it, with the line from the key file that
starts with `AGE-SECRET-KEY-1`:

```yaml
    DRIVE_ENCRYPTION_KEY: AGE-SECRET-KEY-1...
```

Save and close. This prints the public key of what is in the file now, without showing the
key itself. It must be the one from step 1:

```bash
sops decrypt --extract '["stringData"]["DRIVE_ENCRYPTION_KEY"]' \
  apps/omohide-poroporo/omohide-poroporo-secrets.sops.yaml | tr ' ' '\n' | age-keygen -y
```

### 3. Register it

CI refuses a secret that is not in `scripts/rotation.yaml`. Add this below
`omohide-gdrive-refresh-token`, above `not_secret:`

```yaml
  omohide-drive-encryption-key:
    description: >-
      Opens the album's photos in Google Drive. Losing it loses them. Never replace it: a new key
      goes in front of the old one (docs/12-omohide-encryption.md).
    auto: false
    generator: {type: manual}
    targets:
      - {file: apps/omohide-poroporo/omohide-poroporo-secrets.sops.yaml, key: DRIVE_ENCRYPTION_KEY}
```

`auto: false` keeps it out of `just rotate-secrets`. Check the entry:

```bash
scripts/rotate.py check
```

### 4. Bring it to `main`

Look at the change first. In the secrets file, the new line must read `ENC[...]`:

```bash
git diff
```

Commit both files, open a pull request and merge it once `validate` is green.

### 5. Check that the album started

Flux picks the change up within about a minute, and Reloader then restarts the album. It is
away for a few seconds. To speed Flux up:

```bash
flux reconcile kustomization omohide-poroporo --with-source
kubectl -n omohide-poroporo rollout status deploy/omohide-poroporo
kubectl -n omohide-poroporo get pods
```

The pod must be `Running`, `1/1`, and only a few minutes old. If it is not, see
[The album does not start](#the-album-does-not-start).

Nothing is encrypted yet: the key alone changes nothing.

### 6. Turn it on

1. Log in to the album as an owner and open 通知.
2. Find Googleドライブの暗号化 and turn on 「写真・動画を暗号化」. If it is not there, the album has
   no key yet: wait a minute and load the page again.
3. The question shows a public key. Go on **only if it is the one from step 1**.

From here on everything new is encrypted, and older photos follow by themselves in the
background. The originals stay in Drive's trash for 30 days, where Google can still read them
and they take up space.

### 7. Try one video

Add a video from your phone right away and play it, also from the middle. In Google Drive, its
name must end in `.age`.

If something is wrong, turn the switch off. That stops the work on the older photos, and what
is encrypted already still opens in the album.

When all is well, delete the key file from your computer. The password manager has it:

```bash
rm ~/omohide-key.txt
```

## Change the key

Do this when somebody else may have seen it. It takes seconds, and no photo is encrypted again.

> **Never replace the old key with the new one in one go.** The album needs both for the
> change, and does not start without the old one. This also means: no `just rotate-secret` for
> this key.

1. Make a new key and save it in your password manager, next to the old one:

   ```bash
   age-keygen -o ~/omohide-key-new.txt
   age-keygen -y ~/omohide-key-new.txt
   ```

2. Open the secrets file with `sops` as in [step 2](#2-give-it-to-the-album) and put the new key
   **in front of** the old one, in the same line, with a space between them:

   ```yaml
       DRIVE_ENCRYPTION_KEY: AGE-SECRET-KEY-1(new) AGE-SECRET-KEY-1(old)
   ```

   The command that prints the public key now prints two. The new one must come first.

3. Bring it to `main` and [check that the album started](#5-check-that-the-album-started).

4. Open 通知 in the album. Once it says 「新しい鍵への切り替えが終わりました」, the old key can go.
   That is usually within a minute. If it still says that it is switching, leave both keys in
   place and look again later.

5. Remove the old key from the line, bring that to `main`, and check again that the album
   started and that a photo and a video open. Then delete the old key from your password manager
   and the file from your computer.

## The album does not start

A key that does not fit stops the album at the start, before it changes anything. The reason is
in its log:

```bash
kubectl -n omohide-poroporo logs deploy/omohide-poroporo --tail=30
kubectl -n omohide-poroporo logs deploy/omohide-poroporo --tail=30 --previous
```

| The log says | What happened | What to do |
|---|---|---|
| `DRIVE_ENCRYPTION_KEY cannot be used` | The line is no key, or a part of it is missing | Paste the `AGE-SECRET-KEY-1` line again |
| `DRIVE_ENCRYPTION_KEY holds another key` | The old key was replaced, not joined by the new one | Put the old one back behind the new one. The log names the public key that the album needs |
| `DRIVE_ENCRYPTION_KEY is not set` | The key was removed while photos need it | Put it back from your password manager |
| Nothing about the key | Something else | Look at the rest of the log |

**The quickest way back** is to revert the commit. That is safe here: an album that did not
start has changed nothing.

If the pod did not restart at all, Flux may not have applied the change:

```bash
flux get kustomization omohide-poroporo
kubectl -n omohide-poroporo get events --sort-by=.lastTimestamp | tail -20
```

## If the key is lost

It is in three places, so look in the others first:

1. Your password manager.
2. This repo, as long as you have the SOPS key:

   ```bash
   sops decrypt --extract '["stringData"]["DRIVE_ENCRYPTION_KEY"]' \
     apps/omohide-poroporo/omohide-poroporo-secrets.sops.yaml
   ```

3. The cluster, as long as it runs:

   ```bash
   kubectl -n omohide-poroporo get secret omohide-poroporo-secrets \
     -o jsonpath='{.data.DRIVE_ENCRYPTION_KEY}' | base64 -d
   ```

Both commands show the key on your screen. Save it in your password manager at once.

If all three are gone, every encrypted photo, video and database copy is lost for good. The
password manager is there for the day when the server and this repo's key are gone together, so
never let it be the one that is missing.

To open the photos without the album, with only the key and Google Drive, see
[Without the album](https://github.com/alexandre-k/omohide-poroporo#without-the-album).
