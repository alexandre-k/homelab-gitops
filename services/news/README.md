# news (Altera News)

The source lives in its own repository, [alexandre-k/altera-news](https://github.com/alexandre-k/altera-news).
This folder only pins the commit that is deployed here:

- `ALTERA_REF`: the full commit SHA of altera-news to build.

Bump it to deploy a new version. `.github/workflows/build-news.yaml` builds that commit's
Dockerfile, pushes `ghcr.io/<owner>/altera-news`, and pins `apps/news/deployment.yaml`
to the new tag@digest. Runbook: `docs/10-news.md`.
