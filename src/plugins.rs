//! Match the running Host's web graph, including profile-installed packages.
//! Never execute a plugin script or keep the boot graph's configuration.
use super::*;
use std::collections::HashSet;

fn browser_modules(html: &str) -> Option<HashSet<String>> {
    let (_, script) = html.split_once(r#"globalThis["__DSH_BOOT__"]"#)?;
    let script = script.trim_start().strip_prefix('=')?;
    let graph = serde_json::Deserializer::from_str(script)
        .into_iter::<Value>()
        .next()?
        .ok()?;
    graph["entries"]
        .as_array()?
        .iter()
        .map(|entry| entry["id"].as_str().map(str::to_owned))
        .collect()
}

impl Api {
    fn browser_modules(&self) -> Option<HashSet<String>> {
        const LIMIT: u64 = 2 << 20;
        let response = self
            .client
            .get(format!("{}/", self.origin))
            .header("cookie", &self.cookie)
            .timeout(Duration::from_secs(2))
            .send()
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let mut html = String::new();
        response.take(LIMIT + 1).read_to_string(&mut html).ok()?;
        if html.len() as u64 > LIMIT {
            return None;
        }
        browser_modules(&html)
    }

    pub(super) fn plugins(&self) -> Result<Value> {
        let mut data = self.rpc("pluginManager/listPlugins", json!({}))?;
        let modules = self.browser_modules();
        for entry in data.as_array_mut().context("无效的插件清单")? {
            *entry = project(entry, modules.as_ref());
        }
        Ok(data)
    }
}

fn project(x: &Value, modules: Option<&HashSet<String>>) -> Value {
    let name = s(&x["moduleName"]);
    let web = modules.map(|names| names.contains(name));
    json!({
        "entryId":x["entryId"], "title":x["meta"]["title"], "description":x["meta"]["description"],
        "writable":x["patchId"].is_string() && x["readOnlyReason"].is_null(),
        "moduleName":name, "enabled":x["enabled"], "phase":x["fiberPhase"], "web":web
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn graph_matches_exact_names_and_discards_config() {
        let html = r#"<script>globalThis["__DSH_BOOT__"] = {"entries":[{"id":"@example/tool","config":{"private":true}}]};</script>"#;
        let modules = browser_modules(html).unwrap();
        assert_eq!(modules.len(), 1);
        let raw = json!({"moduleName":"@example/tool","patchId":"example","fiberPhase":"failed",
            "diagnostic":"sensitive","meta":{"private":true}});
        let projected = project(&raw, Some(&modules));
        assert_eq!(projected["web"], true);
        assert_eq!(projected["writable"], true);
        assert_eq!(projected["phase"], "failed");
        assert!(!projected.to_string().contains("sensitive"));
        assert!(!projected.to_string().contains("private"));
        let other = json!({"moduleName":"@example/tool-extra","patchId":"x","readOnlyReason":"management-required"});
        assert_eq!(project(&other, Some(&modules))["web"], false);
        assert_eq!(project(&other, Some(&modules))["writable"], false);
    }

    #[test]
    fn unknown_graph_is_not_a_negative_result() {
        for html in [
            "",
            r#"globalThis["__DSH_BOOT__"] = {"entries":[{}]}"#,
            r#"globalThis["__DSH_BOOT__"]=notJson()"#,
        ] {
            assert!(browser_modules(html).is_none());
        }
        assert!(project(&json!({"moduleName":"@example/tool"}), None)["web"].is_null());
    }
}
