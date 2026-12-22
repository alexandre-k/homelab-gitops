//! Registered applications allowed to use the Connect popup, branded `/topup`
//! page, and per-app return redirects. Configured via `APPS_JSON` in ConfigMap.

use reqwest::Url;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct RegisteredApp {
    pub id: String,
    pub name: String,
    pub description: String,
    pub icon: String,
    pub allowed_origins: Vec<String>,
    #[serde(default)]
    pub allowed_return_prefixes: Vec<String>,
    #[serde(default)]
    pub default_scopes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PublicApp {
    pub id: String,
    pub name: String,
    pub description: String,
    pub icon: String,
    /// Host of the app's main site (its first https origin), for display.
    pub domain: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedConnect {
    pub app: PublicApp,
    pub target_origin: String,
    pub scopes: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct AppRegistry {
    apps: Vec<RegisteredApp>,
}

fn is_dns_label(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=40).contains(&b.len())
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
        && b.first().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && b.last().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

fn is_scope_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 40
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

fn clean_text(field: &str, s: &str, max: usize) -> Result<String, String> {
    let t = s.trim();
    if t.is_empty() || t.chars().count() > max || t.chars().any(|c| c.is_control()) {
        return Err(format!("invalid app {field}"));
    }
    Ok(t.to_string())
}

fn canonical_origin(raw: &str) -> Result<String, String> {
    let t = raw.trim().trim_end_matches('/');
    if t.is_empty() || t == "*" {
        return Err(format!("invalid origin {raw:?}"));
    }
    let u = Url::parse(t).map_err(|e| format!("invalid origin {raw:?}: {e}"))?;
    if !matches!(u.scheme(), "http" | "https") {
        return Err(format!("origin must be http or https: {raw:?}"));
    }
    if u.host_str().is_none_or(str::is_empty)
        || !u.username().is_empty()
        || u.password().is_some()
        || u.path() != "/"
        || u.query().is_some()
        || u.fragment().is_some()
    {
        return Err(format!("origin must be scheme://host[:port] only: {raw:?}"));
    }
    Ok(u.origin().ascii_serialization())
}

fn validate_return_prefix(raw: &str, origins: &[String]) -> Result<String, String> {
    let t = raw.trim();
    if t.contains("..") || t.contains('\\') || t.chars().any(|c| c.is_control()) {
        return Err(format!("invalid return prefix {raw:?}"));
    }
    let u = Url::parse(t).map_err(|e| format!("invalid return prefix {raw:?}: {e}"))?;
    if !matches!(u.scheme(), "http" | "https")
        || u.host_str().is_none_or(str::is_empty)
        || !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
    {
        return Err(format!("invalid return prefix {raw:?}"));
    }
    let origin = u.origin().ascii_serialization();
    if !origins.contains(&origin) {
        return Err(format!(
            "return prefix {raw:?} does not match any allowed_origins entry"
        ));
    }
    Ok(u.to_string())
}

impl RegisteredApp {
    pub fn public(&self) -> PublicApp {
        let main = self
            .allowed_origins
            .iter()
            .find(|o| o.starts_with("https://"))
            .or(self.allowed_origins.first());
        PublicApp {
            id: self.id.clone(),
            name: self.name.clone(),
            description: self.description.clone(),
            icon: self.icon.clone(),
            domain: main
                .map(|o| o.trim_start_matches("https://").trim_start_matches("http://").to_string())
                .unwrap_or_default(),
        }
    }
}

impl AppRegistry {
    pub fn parse_json(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(Self::default());
        }
        let parsed: Vec<RegisteredApp> =
            serde_json::from_str(trimmed).map_err(|e| format!("APPS_JSON: {e}"))?;
        let mut seen = HashSet::new();
        let mut apps = Vec::with_capacity(parsed.len());
        for mut app in parsed {
            app.id = app.id.trim().to_string();
            if !is_dns_label(&app.id) {
                return Err(format!("APPS_JSON: invalid app id {:?}", app.id));
            }
            if !seen.insert(app.id.clone()) {
                return Err(format!("APPS_JSON: duplicate app id {:?}", app.id));
            }
            app.name = clean_text("name", &app.name, 60)?;
            app.description = clean_text("description", &app.description, 200)?;
            app.icon = app.icon.trim().to_string();
            if !app.icon.starts_with("/icons/")
                || !app.icon.ends_with(".svg")
                || app.icon.contains("..")
                || app.icon.contains('?')
                || app.icon.contains('#')
            {
                return Err(format!("APPS_JSON: invalid icon path {:?}", app.icon));
            }
            if app.allowed_origins.is_empty() {
                return Err(format!(
                    "APPS_JSON: app {:?} needs at least one allowed_origins entry",
                    app.id
                ));
            }
            let mut origins = Vec::with_capacity(app.allowed_origins.len());
            for o in &app.allowed_origins {
                let c = canonical_origin(o)?;
                if !origins.contains(&c) {
                    origins.push(c);
                }
            }
            app.allowed_origins = origins;
            let mut prefixes = Vec::with_capacity(app.allowed_return_prefixes.len());
            for p in &app.allowed_return_prefixes {
                prefixes.push(validate_return_prefix(p, &app.allowed_origins)?);
            }
            app.allowed_return_prefixes = prefixes;
            for s in &mut app.default_scopes {
                *s = s.trim().to_ascii_lowercase();
                if !is_scope_name(s) {
                    return Err(format!("APPS_JSON: invalid scope {:?}", s));
                }
            }
            apps.push(app);
        }
        Ok(AppRegistry { apps })
    }

    pub fn public_list(&self) -> Vec<PublicApp> {
        self.apps.iter().map(RegisteredApp::public).collect()
    }

    pub fn other_apps(&self, current_id: &str) -> Vec<PublicApp> {
        self.apps
            .iter()
            .filter(|a| a.id != current_id)
            .map(RegisteredApp::public)
            .collect()
    }

    pub fn get(&self, id: &str) -> Option<&RegisteredApp> {
        self.apps.iter().find(|a| a.id == id)
    }

    /// Validates `raw_url` against `app_id`'s `allowed_return_prefixes`. Rejects
    /// open redirects, scheme-relative URLs, non-HTTP(S) schemes, userinfo,
    /// backslashes, and encoded traversal tricks.
    pub fn validate_return_url(&self, app_id: &str, raw_url: &str) -> Option<String> {
        let t = raw_url.trim();
        if t.is_empty() || t.starts_with("//") || t.contains('\\') || t.chars().any(|c| c.is_control()) {
            return None;
        }
        let lower = t.to_ascii_lowercase();
        if lower.contains("%2f") || lower.contains("%5c") || lower.contains("%2e") || lower.contains("..") {
            return None;
        }
        let mut u = Url::parse(t).ok()?;
        if !matches!(u.scheme(), "http" | "https")
            || u.host_str().is_none_or(str::is_empty)
            || !u.username().is_empty()
            || u.password().is_some()
        {
            return None;
        }
        if u.path_segments()
            .is_some_and(|mut segs| segs.any(|s| s == "." || s == ".."))
        {
            return None;
        }
        let app = self.get(app_id.trim())?;
        let matches_prefix = app.allowed_return_prefixes.iter().any(|prefix| {
            let Ok(p) = Url::parse(prefix) else {
                return false;
            };
            if u.scheme() != p.scheme()
                || u.host_str() != p.host_str()
                || u.port_or_known_default() != p.port_or_known_default()
            {
                return false;
            }
            let up = u.path();
            let pp = p.path();
            up == pp
                || pp == "/"
                || (pp.ends_with('/') && up.starts_with(pp))
                || (up.starts_with(pp) && up.as_bytes().get(pp.len()) == Some(&b'/'))
        });
        if !matches_prefix {
            return None;
        }
        u.set_fragment(None);
        Some(u.to_string())
    }

    pub fn resolve_connect(
        &self,
        id: &str,
        origin: Option<&str>,
        requested_services: &[String],
        request_is_https: bool,
    ) -> Result<ResolvedConnect, &'static str> {
        let app = self.get(id.trim()).ok_or("unknown app")?;
        let target_origin = match origin.map(str::trim).filter(|o| !o.is_empty()) {
            Some(raw) => {
                let c = canonical_origin(raw).map_err(|_| "unregistered origin")?;
                if app.allowed_origins.iter().any(|o| o == &c) {
                    c
                } else {
                    return Err("unregistered origin");
                }
            }
            None => {
                if app.allowed_origins.len() == 1 {
                    app.allowed_origins[0].clone()
                } else {
                    let want_prefix = if request_is_https {
                        "https://"
                    } else {
                        "http://"
                    };
                    let mut matches = app
                        .allowed_origins
                        .iter()
                        .filter(|o| o.starts_with(want_prefix));
                    match (matches.next(), matches.next()) {
                        (Some(only), None) => only.clone(),
                        _ => return Err("origin required"),
                    }
                }
            }
        };

        let mut clean_req = Vec::new();
        for s in requested_services {
            let s = s.trim().to_ascii_lowercase();
            if s.is_empty() {
                continue;
            }
            if !is_scope_name(&s) {
                return Err("invalid scope");
            }
            if !app.default_scopes.is_empty() && !app.default_scopes.iter().any(|d| d == &s) {
                return Err("scope not allowed for this app");
            }
            if !clean_req.contains(&s) {
                clean_req.push(s);
            }
        }
        let scopes = if clean_req.is_empty() {
            app.default_scopes.clone()
        } else {
            clean_req
        };

        Ok(ResolvedConnect {
            app: app.public(),
            target_origin,
            scopes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"[
      {
        "id": "trailgraph",
        "name": "TrailGraph",
        "description": "Turn trail map photos into routable GPS graphs.",
        "icon": "/icons/trailgraph.svg",
        "allowed_origins": ["https://trailgraph.packetwraith.site", "http://trailgraph.home.arpa"],
        "allowed_return_prefixes": ["https://trailgraph.packetwraith.site/", "http://trailgraph.home.arpa/"],
        "default_scopes": ["llm"]
      },
      {
        "id": "product-research",
        "name": "Product Research",
        "description": "Deep multi-source product comparisons.",
        "icon": "/icons/product-research.svg",
        "allowed_origins": ["https://research.packetwraith.site", "http://product-research.home.arpa"],
        "allowed_return_prefixes": ["https://research.packetwraith.site/", "http://product-research.home.arpa/"],
        "default_scopes": ["llm"]
      }
    ]"#;

    #[test]
    fn parses_valid_registry_and_rejects_bad_entries() {
        let reg = AppRegistry::parse_json(SAMPLE).unwrap();
        assert_eq!(reg.public_list().len(), 2);
        assert_eq!(reg.public_list()[0].id, "trailgraph");
        assert!(AppRegistry::parse_json("").unwrap().public_list().is_empty());

        assert!(AppRegistry::parse_json(r#"[{"id":"Bad_ID","name":"X","description":"Y","icon":"/icons/x.svg","allowed_origins":["https://x.example"]}]"#).is_err());
        assert!(AppRegistry::parse_json(r#"[{"id":"x","name":"X","description":"Y","icon":"/icons/x.svg","allowed_origins":["*"]}]"#).is_err());
        assert!(AppRegistry::parse_json(r#"[{"id":"x","name":"X","description":"Y","icon":"/icons/x.svg","allowed_origins":["https://x.example/path"]}]"#).is_err());
        assert!(AppRegistry::parse_json(r#"[{"id":"x","name":"X","description":"Y","icon":"/icons/x.svg","allowed_origins":["https://x.example"],"allowed_return_prefixes":["https://other.example/"]}]"#).is_err());
        assert!(AppRegistry::parse_json(r#"[{"id":"x","name":"X","description":"Y","icon":"/icons/../secret.svg","allowed_origins":["https://x.example"]}]"#).is_err());
        assert!(AppRegistry::parse_json(r#"[{"id":"x","name":"X","description":"Y","icon":"/icons/x.svg","allowed_origins":["https://x.example"]},{"id":"x","name":"X2","description":"Y2","icon":"/icons/x.svg","allowed_origins":["https://x.example"]}]"#).is_err());
    }

    #[test]
    fn resolve_connect_enforces_registered_origins_and_scopes() {
        let reg = AppRegistry::parse_json(SAMPLE).unwrap();
        // TrailGraph legacy parameters mapped through the registry
        let r = reg
            .resolve_connect(
                "trailgraph",
                Some("https://trailgraph.packetwraith.site/"),
                &["llm".into()],
                true,
            )
            .unwrap();
        assert_eq!(r.target_origin, "https://trailgraph.packetwraith.site");
        assert_eq!(r.scopes, vec!["llm"]);

        // Without explicit origin, uses unique scheme-matched origin
        let r = reg.resolve_connect("trailgraph", None, &[], true).unwrap();
        assert_eq!(r.target_origin, "https://trailgraph.packetwraith.site");
        let r = reg.resolve_connect("trailgraph", None, &[], false).unwrap();
        assert_eq!(r.target_origin, "http://trailgraph.home.arpa");

        // Unregistered origin is refused
        assert_eq!(
            reg.resolve_connect("trailgraph", Some("https://evil.example"), &[], true),
            Err("unregistered origin")
        );
        // Unknown app is refused
        assert_eq!(
            reg.resolve_connect("evil", Some("https://trailgraph.packetwraith.site"), &[], true),
            Err("unknown app")
        );
        // Scope outside app's default_scopes is refused
        assert_eq!(
            reg.resolve_connect(
                "trailgraph",
                Some("https://trailgraph.packetwraith.site"),
                &["vpn".into()],
                true
            ),
            Err("scope not allowed for this app")
        );
    }

    #[test]
    fn return_url_open_redirect_protection() {
        let reg = AppRegistry::parse_json(SAMPLE).unwrap();
        assert_eq!(
            reg.validate_return_url("trailgraph", "https://trailgraph.packetwraith.site/"),
            Some("https://trailgraph.packetwraith.site/".into())
        );
        assert_eq!(
            reg.validate_return_url("trailgraph", "https://trailgraph.packetwraith.site/map?id=1#frag"),
            Some("https://trailgraph.packetwraith.site/map?id=1".into())
        );
        for bad in [
            "",
            "https://evil.example/",
            "https://trailgraph.packetwraith.site.evil.example/",
            "https://trailgraph.packetwraith.site@evil.example/",
            "//evil.example/foo",
            "javascript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "https://trailgraph.packetwraith.site\\@evil.example",
            "https://trailgraph.packetwraith.site/%2f..%2fevil",
            "https://trailgraph.packetwraith.site/..\n",
            "http://trailgraph.packetwraith.site/", // wrong scheme
            "https://research.packetwraith.site/",   // another app's origin
        ] {
            assert_eq!(reg.validate_return_url("trailgraph", bad), None, "accepted bad url {bad:?}");
        }
        assert_eq!(
            reg.validate_return_url("unknown", "https://trailgraph.packetwraith.site/"),
            None
        );
    }
}
