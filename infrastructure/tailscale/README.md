# Tailscale operator

Puts Services with `loadBalancerClass: tailscale` on the tailnet, each as its own
machine. Used for the Bitcoin node (`apps/tailnet`): nothing it exposes is public.

| Tailnet machine | Service | Ports |
|---|---|---|
| `bitcoind` | `bitcoind/bitcoind-tailnet` | 8332 REST + RPC, 8333 P2P (BIP157 filters) |
| `liana-node` | `fulcrum/fulcrum-tailnet` | 50001 Electrum (TCP) |

## One-time setup (by hand)

1. **Tailnet policy**: add the tags in the admin console (Access controls):

   ```json
   "tagOwners": {
     "tag:k8s-operator": [],
     "tag:k8s": ["tag:k8s-operator"]
   }
   ```

2. **OAuth client**: Settings → Trust credentials → new OAuth client with *write* on
   General/Services, Devices/Core and Keys/Auth Keys, tagged `tag:k8s-operator`.

3. **Secret** (never commit it unencrypted):

   ```sh
   cat > infrastructure/tailscale/operator-oauth.sops.yaml <<YAML
   apiVersion: v1
   kind: Secret
   metadata:
     name: operator-oauth
     namespace: tailscale
   type: Opaque
   stringData:
     client_id: "<client id>"
     client_secret: "<client secret>"
   YAML
   sops --encrypt --in-place infrastructure/tailscale/operator-oauth.sops.yaml
   ```

   Then uncomment it in `kustomization.yaml` and register both keys in
   `scripts/rotation.yaml` (a `manual` group, as below), or `just validate` fails:

   ```yaml
     tailscale-operator-oauth:
       description: Tailscale OAuth client of the k8s operator (Trust credentials page)
       auto: false
       generator: {type: manual}
       targets:
         - {file: infrastructure/tailscale/operator-oauth.sops.yaml, key: client_secret}
   ```

   and under `not_secret`:

   ```yaml
     - {file: infrastructure/tailscale/operator-oauth.sops.yaml, keys: [client_id]}
   ```

4. **Share**: share `liana-node` (and `bitcoind` if they need filters or REST) with
   each friend, with an ACL that only allows those ports. REST on 8332 has no
   authentication.

Until step 3 is done the `tailscale` Flux Kustomization stays not ready; it is on
its own so that nothing else waits on it.
