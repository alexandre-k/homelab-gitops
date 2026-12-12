# Disabled Flux Kustomizations

Files here are not applied: Flux only reads `clusters/prod/`.
To turn one back on, `git mv` it into `clusters/prod/`.

- `tailscale.yaml` (`tailscale`, `tailnet`): parked while Tailscale is not in use.
  Both were suspended when they were moved, so Flux removed only the two
  Kustomization objects and left what they had applied (the `tailscale`
  namespace, the tailscale-operator HelmRelease, the tailnet Services) in place.
