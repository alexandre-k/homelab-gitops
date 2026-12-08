#!/usr/bin/env python3
"""One-command secret rotation for the SOPS-encrypted secrets in this repo.

    rotate.py list
    rotate.py rotate --all                       # every group with auto: true
    rotate.py rotate immich-db vaultwarden-admin # named groups (manual ones allowed)
    rotate.py rotate hermes-telegram-token --manual   # prompt / $ROTATE_VALUE
    rotate.py verify --report .rotation-report.json   # wait for Flux + Reloader
    rotate.py check                              # every sops file is in the registry

Plaintext never touches the disk: values go to `sops set --value-stdin` and are
read back with `sops decrypt --extract` into memory only. Registry:
scripts/rotation.yaml.
"""
from __future__ import annotations

import argparse
import base64
import getpass
import json
import os
import re
import secrets
import string
import subprocess
import sys
import time
import urllib.error
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parent.parent
REGISTRY = ROOT / "scripts" / "rotation.yaml"
CF_API = "https://api.cloudflare.com/client/v4"
CHARSETS = {
    "alnum": string.ascii_letters + string.digits,
    "hex": "0123456789abcdef",
    "urlsafe": string.ascii_letters + string.digits + "-_",
}


def log(msg: str) -> None:
    print(msg, file=sys.stderr, flush=True)


def die(msg: str) -> "None":
    log(f"error: {msg}")
    sys.exit(1)


# ---------------------------------------------------------------- sops helpers
def run(cmd: list[str], *, stdin: str | None = None, check: bool = True) -> str:
    proc = subprocess.run(cmd, input=stdin, capture_output=True, text=True, cwd=ROOT)
    if check and proc.returncode != 0:
        raise RuntimeError(f"{cmd[0]} {cmd[1] if len(cmd) > 1 else ''} failed: {proc.stderr.strip()}")
    return proc.stdout


@dataclass
class Target:
    file: str
    key: str
    pattern: str | None = None

    def doc(self) -> dict:
        docs = list(yaml.safe_load_all((ROOT / self.file).read_text()))
        if len(docs) != 1:
            die(f"{self.file}: exactly one YAML document per *.sops.yaml is required")
        return docs[0]

    def section(self) -> str:
        doc = self.doc()
        for sec in ("stringData", "data"):
            if self.key in (doc.get(sec) or {}):
                return sec
        die(f"{self.file}: key {self.key!r} not found under data/stringData")
        return ""  # unreachable

    def secret_ref(self) -> tuple[str, str]:
        md = self.doc()["metadata"]
        return md.get("namespace", "default"), md["name"]

    def read(self) -> str:
        sec = self.section()
        raw = run(["sops", "decrypt", "--extract", f'["{sec}"]["{self.key}"]', self.file])
        return base64.b64decode(raw).decode() if sec == "data" else raw

    def write(self, value: str) -> None:
        sec = self.section()
        stored = base64.b64encode(value.encode()).decode() if sec == "data" else value
        run(["sops", "set", "--value-stdin", self.file, f'["{sec}"]["{self.key}"]'],
            stdin=json.dumps(stored))

    def render(self, new: str) -> str:
        """Full stored value for this target given the group's new credential."""
        if not self.pattern:
            return new
        current = self.read()
        rx = re.compile(self.pattern)
        if not rx.search(current):
            die(f"{self.file}:{self.key}: pattern {self.pattern!r} does not match the current value")
        return rx.sub(lambda m: m.group(1) + new, current, count=1)


@dataclass
class Group:
    name: str
    description: str
    auto: bool
    generator: dict
    targets: list[Target]
    post_apply: dict | None = None
    value: str | None = field(default=None, repr=False)


def load_registry() -> tuple[dict[str, Group], list[dict]]:
    data = yaml.safe_load(REGISTRY.read_text())
    groups = {}
    for name, g in data["groups"].items():
        groups[name] = Group(
            name=name,
            description=g.get("description", ""),
            auto=bool(g.get("auto", False)),
            generator=g["generator"],
            targets=[Target(**t) for t in g["targets"]],
            post_apply=g.get("post_apply"),
        )
    return groups, data.get("not_secret", [])


# ----------------------------------------------------------------- generators
def cf_request(method: str, path: str, body: dict | None = None) -> dict:
    token = os.environ.get("CLOUDFLARE_API_TOKEN")
    if not token:
        raise RuntimeError("CLOUDFLARE_API_TOKEN is not set (token with Tunnel:Edit / API Tokens:Edit)")
    req = urllib.request.Request(
        CF_API + path,
        method=method,
        data=json.dumps(body or {}).encode(),
        headers={"Authorization": f"Bearer {token}", "Content-Type": "application/json"},
    )
    try:
        with urllib.request.urlopen(req, timeout=30) as resp:
            payload = json.load(resp)
    except urllib.error.HTTPError as e:
        raise RuntimeError(f"Cloudflare API {method} {path}: HTTP {e.code} {e.read().decode()[:300]}") from None
    if not payload.get("success"):
        raise RuntimeError(f"Cloudflare API {method} {path}: {payload.get('errors')}")
    return payload["result"]


def manual_value(group: Group) -> str:
    env_name = "ROTATE_VALUE_" + re.sub(r"[^A-Z0-9]", "_", group.name.upper())
    for name in (env_name, "ROTATE_VALUE"):
        if os.environ.get(name):
            return os.environ[name].strip("\n")
    if not sys.stdin.isatty():
        raise RuntimeError(f"{group.name} needs a value: set {env_name} (or ROTATE_VALUE)")
    log(f"\n{group.name}: {group.description}")
    first = getpass.getpass("  new value: ")
    if not first or first != getpass.getpass("  repeat:    "):
        raise RuntimeError("values empty or did not match")
    return first


def generate(group: Group, force_manual: bool) -> tuple[str, callable | None]:
    """Return (new value, commit hook). The hook runs after the files are written
    and before anything is committed, so a failed upstream call can be undone."""
    gen = group.generator
    kind = "manual" if force_manual and gen["type"] != "never" else gen["type"]

    if kind == "never":
        raise RuntimeError(f"{group.name} must not be rotated: {group.description}")
    if kind == "manual":
        return manual_value(group), None
    if kind == "random":
        alphabet = CHARSETS[gen.get("charset", "alnum")]
        return "".join(secrets.choice(alphabet) for _ in range(int(gen.get("length", 40)))), None

    if kind == "cloudflare-tunnel":
        current = json.loads(group.targets[0].read())
        account = os.environ.get("CLOUDFLARE_ACCOUNT_ID") or current["AccountTag"]
        tunnel = current["TunnelID"]
        new_secret = base64.b64encode(secrets.token_bytes(32)).decode()
        creds = json.dumps({"AccountTag": account, "TunnelSecret": new_secret, "TunnelID": tunnel})

        def push() -> None:
            cf_request("PATCH", f"/accounts/{account}/cfd_tunnel/{tunnel}", {"tunnel_secret": new_secret})
            log(f"  cloudflare: tunnel {tunnel} secret rotated upstream")

        return creds, push

    if kind == "cloudflare-token":
        token_id = os.environ.get(gen.get("token_id_env", "CF_DNS_TOKEN_ID"))
        if not token_id:
            raise RuntimeError(f"{gen.get('token_id_env')} is not set (id of the token to roll)")
        # Rolling is the upstream change; it happens first because the API is
        # what produces the value. If writing fails afterwards, re-run the group.
        new = cf_request("PUT", f"/user/tokens/{token_id}/value")
        log(f"  cloudflare: API token {token_id} rolled upstream")
        return str(new), None

    raise RuntimeError(f"unknown generator {kind!r}")


# ------------------------------------------------------------------- commands
def cmd_list(groups: dict[str, Group], _args) -> int:
    for g in groups.values():
        flag = "auto  " if g.auto else g.generator["type"].ljust(6)[:6]
        print(f"{g.name:28} {flag} {g.description}")
    return 0


def cmd_rotate(groups: dict[str, Group], args) -> int:
    if args.all:
        selected = [g for g in groups.values() if g.auto]
    else:
        unknown = [n for n in args.groups if n not in groups]
        if unknown:
            die(f"unknown group(s): {', '.join(unknown)} (see `rotate.py list`)")
        selected = [groups[n] for n in args.groups]
    if not selected:
        die("nothing selected: name groups or pass --all")

    report = {"rotated": [], "skipped": [], "secrets": [], "post_apply": []}
    for group in selected:
        files = sorted({t.file for t in group.targets})
        backup = {f: (ROOT / f).read_bytes() for f in files}
        log(f"rotating {group.name} ...")
        try:
            value, hook = generate(group, args.manual)
            if args.dry_run:
                log(f"  dry-run: would update {', '.join(files)}")
                report["rotated"].append(group.name)
                continue
            for t in group.targets:
                t.write(t.render(value))
            if hook:
                hook()
        except Exception as exc:  # restore every file of this group, keep going
            for f, content in backup.items():
                (ROOT / f).write_bytes(content)
            log(f"  skipped: {exc}")
            report["skipped"].append({"group": group.name, "reason": str(exc)})
            if not args.all:
                return finish(report, args, failed=True)
            continue
        report["rotated"].append(group.name)
        for t in group.targets:
            ns, name = t.secret_ref()
            entry = {"namespace": ns, "name": name, "file": t.file}
            if entry not in report["secrets"]:
                report["secrets"].append(entry)
        if group.post_apply:
            report["post_apply"].append({"group": group.name, **group.post_apply})
            # Kept in memory only for this process; `verify` in the same run uses it.
            group.value = value
        log(f"  ok: {', '.join(files)}")

    rc = finish(report, args, failed=False)
    if rc == 0 and args.verify and report["rotated"] and not args.dry_run:
        return verify(report, args.timeout, {g.name: g.value for g in selected if g.value})
    return rc


def finish(report: dict, args, failed: bool) -> int:
    Path(args.report).write_text(json.dumps(report, indent=2))
    files = sorted({s["file"] for s in report["secrets"]})
    if report["rotated"] and files and args.commit and not args.dry_run:
        run(["git", "add", "--", *files])
        msg = "chore(secrets): rotate " + ", ".join(report["rotated"])
        run(["git", "commit", "-m", msg, "-m", "Generated by scripts/rotate.py. No plaintext in this commit."])
        log(f"committed: {msg}")
        if args.push:
            run(["git", "push"])
            log("pushed")
    for s in report["skipped"]:
        log(f"SKIPPED {s['group']}: {s['reason']}")
    return 1 if failed else 0


# --------------------------------------------------------------------- verify
def kubectl_json(*argv: str) -> dict:
    return json.loads(run(["kubectl", *argv, "-o", "json"]))


def workloads_using(ns: str, secret: str) -> list[str]:
    found = []
    for kind in ("deployments", "statefulsets", "daemonsets"):
        for item in kubectl_json("-n", ns, "get", kind).get("items", []):
            if f'"{secret}"' in json.dumps(item["spec"]["template"]["spec"]):
                found.append(f"{kind[:-1]}/{item['metadata']['name']}")
    return found


def wait_flux_revision(timeout: int) -> None:
    head = run(["git", "rev-parse", "HEAD"]).strip()
    run(["flux", "reconcile", "source", "git", "flux-system"], check=False)
    deadline = time.time() + timeout
    pending = {"infrastructure", "apps"}
    while pending and time.time() < deadline:
        for ks in list(pending):
            st = kubectl_json("-n", "flux-system", "get", "kustomization", ks).get("status", {})
            if head in st.get("lastAppliedRevision", ""):
                pending.discard(ks)
        if pending:
            run(["flux", "reconcile", "kustomization", sorted(pending)[0]], check=False)
            time.sleep(5)
    if pending:
        raise RuntimeError(f"Flux did not apply {head[:8]} to {pending} within {timeout}s")
    log(f"flux: {head[:8]} applied")


def verify(report: dict, timeout: int, values: dict[str, str] | None = None) -> int:
    ok = True
    try:
        wait_flux_revision(timeout)
    except RuntimeError as exc:
        log(f"FAIL {exc}")
        return 1
    for s in report["secrets"]:
        for wl in workloads_using(s["namespace"], s["name"]):
            proc = subprocess.run(["kubectl", "-n", s["namespace"], "rollout", "status", wl, f"--timeout={timeout}s"],
                                  capture_output=True, text=True)
            ok &= proc.returncode == 0
            log(f"{'ok  ' if proc.returncode == 0 else 'FAIL'} {s['namespace']}/{wl} (secret {s['name']})")
    for hook in report.get("post_apply", []):
        value = (values or {}).get(hook["group"])
        if value is None:  # separate `verify` run: read the committed value back
            groups, _ = load_registry()
            value = groups[hook["group"]].targets[0].read()
        cmd = ["kubectl", "-n", hook["namespace"], "exec", "-i", hook["target"], "-c", hook["container"], "--", *hook["command"]]
        proc = subprocess.run(cmd, input=value, capture_output=True, text=True)
        ok &= proc.returncode == 0
        log(f"{'ok  ' if proc.returncode == 0 else 'FAIL'} post_apply {hook['group']}")
    return 0 if ok else 1


def cmd_verify(_groups, args) -> int:
    return verify(json.loads(Path(args.report).read_text()), args.timeout)


# ---------------------------------------------------------------------- check
def cmd_check(groups: dict[str, Group], not_secret: list[dict]) -> int:
    """Every key of every sops file is either rotatable or declared not_secret."""
    covered = {(t.file, t.key) for g in groups.values() for t in g.targets}
    covered |= {(n["file"], k) for n in not_secret for k in n["keys"]}
    errors = []
    for path in sorted(list(ROOT.glob("apps/**/*.sops.yaml")) + list(ROOT.glob("infrastructure/**/*.sops.yaml"))):
        rel = str(path.relative_to(ROOT))
        docs = list(yaml.safe_load_all(path.read_text()))
        if len(docs) != 1:
            errors.append(f"{rel}: {len(docs)} documents (one Secret per file)")
            continue
        for sec in ("data", "stringData"):
            for key in (docs[0].get(sec) or {}):
                if (rel, key) not in covered:
                    errors.append(f"{rel}: key {key!r} missing from scripts/rotation.yaml")
    for f, k in covered:
        if not (ROOT / f).exists():
            errors.append(f"scripts/rotation.yaml references missing file {f}")
    for e in errors:
        log(e)
    log("rotation registry: ok" if not errors else f"rotation registry: {len(errors)} problem(s)")
    return 1 if errors else 0


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="cmd", required=True)
    sub.add_parser("list")
    sub.add_parser("check")
    r = sub.add_parser("rotate")
    r.add_argument("groups", nargs="*")
    r.add_argument("--all", action="store_true", help="every group with auto: true")
    r.add_argument("--manual", action="store_true", help="supply the value yourself (prompt / $ROTATE_VALUE)")
    r.add_argument("--dry-run", action="store_true")
    r.add_argument("--commit", action="store_true")
    r.add_argument("--push", action="store_true")
    r.add_argument("--verify", action="store_true", help="after pushing, wait for Flux + Reloader rollouts")
    r.add_argument("--report", default=str(ROOT / ".rotation-report.json"))
    r.add_argument("--timeout", type=int, default=600)
    v = sub.add_parser("verify")
    v.add_argument("--report", default=str(ROOT / ".rotation-report.json"))
    v.add_argument("--timeout", type=int, default=600)
    args = p.parse_args()

    groups, not_secret = load_registry()
    if args.cmd == "list":
        return cmd_list(groups, args)
    if args.cmd == "check":
        return cmd_check(groups, not_secret)
    if args.cmd == "verify":
        return cmd_verify(groups, args)
    if args.push and not args.commit:
        die("--push requires --commit")
    return cmd_rotate(groups, args)


if __name__ == "__main__":
    sys.exit(main())
