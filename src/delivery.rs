//! Client-side identities survive lost HTTP responses and session switches.
use crate::pictures::Version;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

// A subscription epoch and the worker that issued a write can both end
// before the user reselects the setting. Keep that obligation with the draft.
#[derive(Default)]
pub struct SessionOptions {
    pending: Option<(String, &'static str)>,
    failed: HashMap<String, HashSet<&'static str>>,
}
impl SessionOptions {
    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }
    pub fn begin(&mut self, session: &str, method: &'static str) {
        debug_assert!(!self.pending());
        self.pending = Some((session.to_owned(), method));
    }
    pub fn finish(&mut self, confirmed: bool) {
        let Some((session, method)) = self.pending.take() else {
            return;
        };
        if !confirmed {
            self.failed.entry(session).or_default().insert(method);
        } else if let Some(failed) = self.failed.get_mut(&session) {
            failed.remove(method);
            if failed.is_empty() {
                self.failed.remove(&session);
            }
        }
    }
    pub fn failed(&self, session: &str) -> Option<&HashSet<&'static str>> {
        self.failed.get(session)
    }
}

struct Submission {
    text: String,
    file: Option<Version>,
    id: Uuid,
}

#[derive(Default)]
pub struct Outbox(HashMap<String, Submission>);
impl Outbox {
    /// A file that changed makes another message. The Harness would take it
    /// for the earlier one, and leave it out.
    pub fn request(&mut self, session: &str, text: &str, file: Option<Version>) -> Uuid {
        if let Some(previous) = self.0.get(session)
            && previous.text == text
            && previous.file == file
        {
            return previous.id;
        }
        let id = Uuid::new_v4();
        self.0.insert(
            session.into(),
            Submission {
                text: text.into(),
                file,
                id,
            },
        );
        id
    }
    pub fn complete(&mut self, session: &str) {
        self.0.remove(session);
    }
}

/// Requests for approval. `position` is the record up to which the history
/// has to be read before it tells what a request is about.
#[derive(Default)]
pub struct Approvals {
    pub items: Vec<Value>,
    sending: HashSet<String>,
}
impl Approvals {
    pub fn add(&mut self, v: Value) {
        if !self
            .items
            .iter()
            .any(|item| item["eventId"] == v["eventId"])
        {
            self.items.push(v);
        }
    }
    /// A session was opened, and the end of its history is there. That has
    /// all that came before the session was opened.
    pub fn opened(&mut self, session: &str) {
        for item in &mut self.items {
            if item["agentId"] == session && item["position"].is_null() {
                item["position"] = json!(0);
            }
        }
    }
    /// Whether a request waits for this record.
    pub fn await_record(&self, seq: u64) -> bool {
        self.items.iter().any(|item| item["position"] == seq)
    }
    pub fn sending(&self, id: &str) -> bool {
        self.sending.contains(id)
    }
    pub fn start(&mut self, id: &str) -> bool {
        self.sending.insert(id.into())
    }
    pub fn finish(&mut self, id: &str, success: bool) -> bool {
        self.sending.remove(id);
        let Some(i) = self.items.iter().position(|item| item["eventId"] == id) else {
            return false;
        };
        if success {
            self.items.remove(i);
        }
        true
    }
}

pub fn refresh_for(event: &str) -> &'static [&'static str] {
    match event {
        "api-session/added" | "api-session/removed" => &["session/list"],
        "permission-presets/catalog-changed" => &["permissionPresets/catalog"],
        "llm/models-updated" | "llm/adapters-updated" | "web/providers-changed" => {
            &["models/catalog"]
        }
        "credentials/reference-updated" | "credentials/record-updated" => {
            &["credentials/describe", "models/catalog"]
        }
        "plugin-manager/changed"
        | "plugin-manager/install-state"
        | "plugin-manager/update-state" => {
            &["pluginManager/listPlugins", "pluginManager/listBundles"]
        }
        "settings/document-updated" => &["settings/describe"],
        "schedule/changed" => &["schedule/list"],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_confirming_the_same_session_and_setting_unblocks_its_draft() {
        let mut options = SessionOptions::default();
        let permission = "permissionPresets/set";
        let model = "session/selectModel";
        options.begin("a", permission);
        assert!(options.pending());
        options.finish(false);
        assert!(!options.pending());
        assert!(options.failed("b").is_none());
        options.begin("b", permission);
        options.finish(true);
        options.begin("a", model);
        options.finish(false);
        options.begin("a", model);
        options.finish(true);
        options.finish(false); // Disconnect with no outstanding setting.
        assert_eq!(options.failed("a"), Some(&HashSet::from([permission])));
        options.begin("a", permission);
        options.finish(true);
        assert!(options.failed("a").is_none());
    }
    #[test]
    fn retry_survives_switch_and_new_intent_gets_new_id() {
        let mut o = Outbox::default();
        let a = o.request("a", "hello", None);
        assert_ne!(a, o.request("b", "hello", None));
        assert_eq!(a, o.request("a", "hello", None));
        o.complete("a");
        let b = o.request("a", "hello", None);
        assert_ne!(a, b);
        let mut log = |content| o.request("a", "hello", Some(("log".into(), Some(content))));
        let c = log(1);
        assert_ne!(b, c);
        assert_eq!(c, log(1));
        assert_ne!(c, log(2));
    }
    #[test]
    fn cancelled_or_acknowledged_approvals_do_not_reappear() {
        let mut a = Approvals::default();
        a.add(json!({"eventId":"1"}));
        assert!(a.start("1"));
        assert!(!a.start("1"));
        assert!(a.finish("1", false));
        assert_eq!(a.items.len(), 1);
        assert!(a.start("1"));
        assert!(a.finish("1", true));
        assert!(!a.finish("1", false));
        assert!(a.items.is_empty());
    }
}
