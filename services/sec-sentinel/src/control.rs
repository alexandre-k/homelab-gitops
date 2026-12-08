//! Deployment control: emergency stop / resume (Flux suspend + GitHub freeze + optional
//! quarantine) and the EMERGENCY_FREEZE watcher that lets GitHub Actions drive the
//! cluster without any inbound connection.

use crate::app::{App, log};
use crate::detect::now_secs;
use serde_json::{Value, json};

pub const SUSPENDED_BY: &str = "sec-sentinel.homelab.dev/suspended-by-emergency-stop";
const FLUX_KINDS: [(&str, &str); 2] = [
    ("kustomizations", "/apis/kustomize.toolkit.fluxcd.io/v1"),
    ("helmreleases", "/apis/helm.toolkit.fluxcd.io/v2"),
];

impl App {
    /// Suspend (or resume) every Flux Kustomization + HelmRelease. Only objects this
    /// tool suspended are resumed, so anything you suspended on purpose stays suspended.
    pub async fn set_flux_suspended(&self, suspend: bool) -> Result<(usize, usize), String> {
        let k = self.kube.as_ref().ok_or("kubernetes API unavailable")?;
        let mut counts = [0usize; 2];
        let ts = now_secs().to_string();
        for (i, (plural, api)) in FLUX_KINDS.iter().enumerate() {
            let list = k.get(&format!("{api}/{plural}")).await?;
            for item in list["items"].as_array().into_iter().flatten() {
                let ns = item["metadata"]["namespace"].as_str().unwrap_or("");
                let name = item["metadata"]["name"].as_str().unwrap_or("");
                let is_suspended = item["spec"]["suspend"] == true;
                let ours = item["metadata"]["annotations"][SUSPENDED_BY].is_string();
                let patch = if suspend && !is_suspended {
                    json!({"metadata": {"annotations": {SUSPENDED_BY: ts}}, "spec": {"suspend": true}})
                } else if !suspend && ours {
                    json!({"metadata": {"annotations": {SUSPENDED_BY: null, "reconcile.fluxcd.io/requestedAt": ts}}, "spec": {"suspend": false}})
                } else {
                    continue;
                };
                k.merge_patch(&format!("{api}/namespaces/{ns}/{plural}/{name}"), &patch)
                    .await?;
                counts[i] += 1;
            }
        }
        Ok((counts[0], counts[1]))
    }

    /// `app`: "namespace/deployment" or a deployment name that is unique cluster-wide.
    async fn resolve_app(&self, app: &str) -> Result<(String, String), String> {
        if let Some((ns, name)) = app.split_once('/') {
            return Ok((ns.to_string(), name.to_string()));
        }
        let k = self.kube.as_ref().ok_or("kubernetes API unavailable")?;
        let mut hits = Vec::new();
        for kind in ["deployments", "statefulsets"] {
            let v: Value = k
                .get(&format!(
                    "/apis/apps/v1/{kind}?fieldSelector=metadata.name%3D{app}"
                ))
                .await?;
            for i in v["items"].as_array().into_iter().flatten() {
                hits.push(
                    i["metadata"]["namespace"]
                        .as_str()
                        .unwrap_or("")
                        .to_string(),
                );
            }
        }
        match hits.as_slice() {
            [ns] => Ok((ns.clone(), app.to_string())),
            [] => Err(format!("no deployment/statefulset named {app}")),
            many => Err(format!(
                "{app} exists in several namespaces ({}); use namespace/{app}",
                many.join(", ")
            )),
        }
    }

    pub async fn emergency_stop(&self, app: Option<&str>, source: &str) -> String {
        let mut lines = vec![format!("🛑 EMERGENCY STOP (by {source})")];
        match self.set_flux_suspended(true).await {
            Ok((ks, hr)) => lines.push(format!(
                "• Flux suspended: {ks} Kustomization(s), {hr} HelmRelease(s) — nothing new deploys"
            )),
            Err(e) => lines.push(format!(
                "• ⚠️ Flux suspend FAILED: {e} — run `just emergency-stop` locally"
            )),
        }
        match &self.gh {
            Some(gh) => {
                match gh.set_variable(&self.cfg.freeze_variable, "true").await {
                    Ok(()) => lines.push(format!(
                        "• GitHub {}=true — Renovate auto-merge halted",
                        self.cfg.freeze_variable
                    )),
                    Err(e) => lines.push(format!(
                        "• ⚠️ could not set {}: {e}",
                        self.cfg.freeze_variable
                    )),
                }
                match gh.disable_all_auto_merge().await {
                    Ok(n) => lines.push(format!("• auto-merge disabled on {n} open PR(s)")),
                    Err(e) => lines.push(format!("• ⚠️ could not disable auto-merge: {e}")),
                }
            }
            None => {
                lines.push("• ⚠️ GH_CONTROL_TOKEN not configured: GitHub freeze NOT set".into())
            }
        }
        if let Some(app) = app.filter(|a| !a.is_empty()) {
            match self.resolve_app(app).await {
                Ok((ns, name)) => match self.quarantine_inner(&ns, &name, true, "", true).await {
                    Ok(t) => lines.push(format!("• {}", t.lines().next().unwrap_or("quarantined"))),
                    Err(e) => lines.push(format!("• ⚠️ quarantine {ns}/{name} failed: {e}")),
                },
                Err(e) => lines.push(format!("• ⚠️ quarantine: {e}")),
            }
        }
        lines.push(
            "Undo with `!resume` (quarantined apps stay isolated until `sec-sentinel release`)."
                .into(),
        );
        log("emergency-stop", &json!({"source": source, "app": app}));
        let msg = lines.join("\n");
        self.notify_matrix(&msg).await;
        msg
    }

    pub async fn resume(&self, source: &str) -> String {
        let mut lines = vec![format!("▶️ RESUME (by {source})")];
        if let Some(gh) = &self.gh {
            match gh.set_variable(&self.cfg.freeze_variable, "false").await {
                Ok(()) => lines.push(format!(
                    "• GitHub {}=false — Renovate auto-merge re-enabled for new pushes",
                    self.cfg.freeze_variable
                )),
                Err(e) => lines.push(format!(
                    "• ⚠️ could not clear {}: {e}",
                    self.cfg.freeze_variable
                )),
            }
        }
        match self.set_flux_suspended(false).await {
            Ok((ks, hr)) => lines.push(format!(
                "• Flux resumed: {ks} Kustomization(s), {hr} HelmRelease(s), reconciling now"
            )),
            Err(e) => lines.push(format!("• ⚠️ Flux resume FAILED: {e}")),
        }
        log("resume", &json!({"source": source}));
        let msg = lines.join("\n");
        self.notify_matrix(&msg).await;
        msg
    }

    pub async fn approve_pr(&self, number: u64, force: bool) -> Result<String, String> {
        let gh = self
            .gh
            .as_ref()
            .ok_or("GH_CONTROL_TOKEN / github_repo not configured")?;
        gh.merge_pr(number, force, &self.cfg.freeze_variable).await
    }

    async fn notify_matrix(&self, msg: &str) {
        if let Some(m) = &self.matrix {
            let _ = m.send(msg).await;
        }
    }

    /// Follow the GitHub variables so GitHub Actions (emergency-control.yml) can stop /
    /// resume the cluster. Acts on transitions only: a GitHub outage never resumes anything.
    pub async fn watch_freeze(&self) {
        let Some(gh) = self.gh.clone() else { return };
        let every = std::time::Duration::from_secs(self.cfg.freeze_poll_seconds.max(10));
        let mut last: Option<bool> = None;
        loop {
            match gh.get_variable(&self.cfg.freeze_variable).await {
                Ok(v) => {
                    let frozen = v.as_deref() == Some("true");
                    match (last, frozen) {
                        (None, true) | (Some(false), true) => {
                            match self.set_flux_suspended(true).await {
                                Err(e) => log("error", &json!({"msg": format!("freeze watcher suspend: {e}")})),
                                Ok((ks, hr)) if ks + hr > 0 => {
                                    self.notify_matrix(&format!("🛑 {} is set on GitHub: suspended {ks} Kustomization(s), {hr} HelmRelease(s).", self.cfg.freeze_variable)).await
                                }
                                Ok(_) => {}
                            }
                        }
                        (Some(true), false) if self.set_flux_suspended(false).await.is_ok() => {
                            self.notify_matrix(&format!(
                                "▶️ {} cleared on GitHub: Flux resumed.",
                                self.cfg.freeze_variable
                            ))
                            .await;
                        }
                        _ => {}
                    }
                    last = Some(frozen);
                }
                Err(e) => log("warn", &json!({"msg": format!("freeze watcher: {e}")})),
            }
            if let Ok(Some(app)) = gh.get_variable(&self.cfg.quarantine_variable).await
                && !app.trim().is_empty()
            {
                let msg = match self.resolve_app(app.trim()).await {
                    Ok((ns, name)) => match self.quarantine_inner(&ns, &name, true, "", true).await
                    {
                        Ok(t) => t,
                        Err(e) => format!("⚠️ quarantine {app} failed: {e}"),
                    },
                    Err(e) => format!("⚠️ quarantine {app}: {e}"),
                };
                let _ = gh.set_variable(&self.cfg.quarantine_variable, "").await;
                self.notify_matrix(&msg).await;
            }
            tokio::time::sleep(every).await;
        }
    }
}
