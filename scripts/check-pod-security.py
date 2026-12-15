#!/usr/bin/env python3
"""Fail if any pod would run as root or outside the Pod Security "restricted" profile.

Reads rendered manifests (a YAML stream, e.g. `flate build all --path clusters/prod`)
from the files given, or stdin, and checks every pod template: Pod, Deployment,
StatefulSet, DaemonSet, ReplicaSet, Job, CronJob. Every container, init containers
included, must have (directly or through the pod securityContext):

  runAsNonRoot: true, and no runAsUser/runAsGroup 0
  allowPrivilegeEscalation: false, privileged unset/false
  capabilities.drop: [ALL] (only NET_BIND_SERVICE may be added back)
  seccompProfile RuntimeDefault or Localhost
and the pod no hostNetwork / hostPID / hostIPC.

Workloads that truly need root are listed, with a reason, in
policy/pod-security-exceptions.yaml. An exception that matches nothing is an
error too, so the list cannot go stale.
"""
import fnmatch
import sys
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parent.parent
EXCEPTIONS = ROOT / "policy" / "pod-security-exceptions.yaml"
WORKLOADS = {"Deployment", "StatefulSet", "DaemonSet", "ReplicaSet", "Job"}


def pod_spec(obj):
    kind = obj.get("kind")
    spec = obj.get("spec") or {}
    if kind == "Pod":
        return spec
    if kind in WORKLOADS:
        return (spec.get("template") or {}).get("spec")
    if kind == "CronJob":
        return (((spec.get("jobTemplate") or {}).get("spec") or {}).get("template") or {}).get("spec")
    return None


def check_container(c, pod_sc):
    sc = c.get("securityContext") or {}
    def eff(key):
        return sc[key] if key in sc else pod_sc.get(key)
    errs = []
    if eff("runAsNonRoot") is not True:
        errs.append("runAsNonRoot is not true")
    if eff("runAsUser") == 0:
        errs.append("runAsUser is 0")
    if eff("runAsGroup") == 0:
        errs.append("runAsGroup is 0")
    if sc.get("privileged"):
        errs.append("privileged")
    if sc.get("allowPrivilegeEscalation") is not False:
        errs.append("allowPrivilegeEscalation is not false")
    caps = sc.get("capabilities") or {}
    if "ALL" not in (caps.get("drop") or []):
        errs.append("capabilities.drop does not contain ALL")
    extra = set(caps.get("add") or []) - {"NET_BIND_SERVICE"}
    if extra:
        errs.append(f"adds capabilities {sorted(extra)}")
    seccomp = (eff("seccompProfile") or {}).get("type")
    if seccomp not in ("RuntimeDefault", "Localhost"):
        errs.append("seccompProfile is not RuntimeDefault/Localhost")
    return errs


def load_exceptions():
    data = yaml.safe_load(EXCEPTIONS.read_text()) if EXCEPTIONS.exists() else None
    out = []
    for e in (data or {}).get("exceptions") or []:
        for field in ("namespace", "kind", "name", "reason"):
            if not e.get(field):
                sys.exit(f"{EXCEPTIONS}: every exception needs {field}: {e}")
        e.setdefault("containers", ["*"])
        e["_used"] = False
        out.append(e)
    return out


def excepted(exceptions, ns, kind, name, container):
    for e in exceptions:
        if ((ns is None or fnmatch.fnmatch(ns, e["namespace"])) and e["kind"] == kind
                and fnmatch.fnmatch(name, e["name"])
                and any(fnmatch.fnmatch(container, p) for p in e["containers"])):
            e["_used"] = True
            return True
    return False


def main(paths):
    streams = [open(p) for p in paths] if paths else [sys.stdin]
    exceptions = load_exceptions()
    failures, checked = [], 0
    for s in streams:
        for obj in yaml.safe_load_all(s):
            if not isinstance(obj, dict):
                continue
            spec = pod_spec(obj)
            if not spec:
                continue
            meta = obj.get("metadata") or {}
            # Charts often render without metadata.namespace (Helm/Flux set it at apply time).
            ns, kind, name = meta.get("namespace"), obj["kind"], meta.get("name", "?")
            where = f"{ns or '<release namespace>'}/{kind}/{name}"
            pod_sc = spec.get("securityContext") or {}
            checked += 1
            pod_errs = [f for f in ("hostNetwork", "hostPID", "hostIPC") if spec.get(f)]
            if pod_errs and not excepted(exceptions, ns, kind, name, "*"):
                failures.append(f"{where}: pod uses {', '.join(pod_errs)}")
            for c in (spec.get("initContainers") or []) + (spec.get("containers") or []):
                errs = check_container(c, pod_sc)
                if errs and not excepted(exceptions, ns, kind, name, c["name"]):
                    failures.append(f"{where} container {c['name']}: " + "; ".join(errs))
    stale = [e for e in exceptions if not e["_used"]]
    for f in failures:
        print(f"  ✗ {f}")
    for e in stale:
        print(f"  ✗ stale exception (matches nothing): {e['namespace']}/{e['kind']}/{e['name']}")
    print(f"  {checked} pod templates checked, {len(failures)} violation(s), "
          f"{sum(e['_used'] for e in exceptions)} documented exception(s) used")
    return 1 if failures or stale else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
