#!/usr/bin/env python3
"""Convert CustomResourceDefinitions into kubeconform JSON schemas (strict).

    scripts/gen-crd-schemas.py CRD.yaml [CRD.yaml ...]

Writes schemas/<group>/<kind>_<version>.json, the layout scripts/validate.sh
passes to kubeconform. Used for CRDs missing from the public CRDs-catalog
(Tetragon). Regenerate after bumping the chart, e.g.:
    helm pull tetragon --repo https://helm.cilium.io --version X --untar -d /tmp/t
    scripts/gen-crd-schemas.py /tmp/t/tetragon/crds-yaml/*.yaml
"""
import json
import sys
from pathlib import Path

import yaml

OUT = Path(__file__).resolve().parent.parent / "schemas"


def strict(node):
    """additionalProperties: false wherever properties are enumerated (like openapi2jsonschema -strict)."""
    if isinstance(node, dict):
        if "properties" in node and "additionalProperties" not in node and not node.get("x-kubernetes-preserve-unknown-fields"):
            node["additionalProperties"] = False
        for v in node.values():
            strict(v)
    elif isinstance(node, list):
        for v in node:
            strict(v)
    return node


for path in sys.argv[1:]:
    for crd in yaml.safe_load_all(open(path)):
        if not crd or crd.get("kind") != "CustomResourceDefinition":
            continue
        group, kind = crd["spec"]["group"], crd["spec"]["names"]["kind"].lower()
        for v in crd["spec"]["versions"]:
            schema = strict(v["schema"]["openAPIV3Schema"])
            # apiVersion/kind/metadata are validated by the API server, not the CRD schema
            schema.setdefault("properties", {}).update({"apiVersion": {"type": "string"}, "kind": {"type": "string"}, "metadata": {"type": "object"}})
            dest = OUT / group / f"{kind}_{v['name']}.json"
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_text(json.dumps(schema, indent=1, sort_keys=True) + "\n")
            print(f"wrote {dest.relative_to(OUT.parent)}")
