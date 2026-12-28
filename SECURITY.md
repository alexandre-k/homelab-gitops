# Security Policy

## Overview

This repository manages a personal homelab Kubernetes cluster via Flux GitOps.

- **Secrets**: All secrets are encrypted at rest with [SOPS](https://github.com/getsops/sops) and `age` (`*.sops.yaml`). Plaintext `Secret` manifests are rejected by CI (`scripts/validate.sh`).
- **Pod Security**: Workloads must comply with the Kubernetes Pod Security `restricted` profile (`runAsNonRoot: true`, `allowPrivilegeEscalation: false`, `capabilities.drop: [ALL]`, `seccompProfile: RuntimeDefault`), enforced by `scripts/check-pod-security.py` and namespace Pod Security Admission labels. Any exceptions must be explicitly documented in `policy/pod-security-exceptions.yaml`.
- **Network Isolation**: Namespaces and workloads use default-deny or least-privilege `NetworkPolicy` rules.

## Reporting a Vulnerability

If you discover a security issue in any custom service or manifest in this repository, please open a private security advisory on GitHub or contact the repository owner directly rather than filing a public issue.
