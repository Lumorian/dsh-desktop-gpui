//! Mirror the Harness workspace stream. Only rebuild the flat sidebar index
//! when the registry, session catalog or search changes, never on a token.
use crate::timeline::s;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Clone)]
pub enum Entry {
    Folder(String, String),
    Session(usize),
}

#[derive(Default)]
pub struct Registry {
    pub folders: Vec<Value>,
    pub selected: String,
    pub collapsed: HashSet<String>,
    pub flat: bool,
    archived: HashSet<String>,
    pub pinned: Vec<String>,
}
fn strings(v: &Value) -> impl Iterator<Item = String> + '_ {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
}
impl Registry {
    pub fn apply(&mut self, mut v: Value) {
        match s(&v["type"]) {
            "replace" | "baseline" => {
                let b = &mut v["value"];
                let Some(items) = b["items"].as_array_mut() else {
                    return;
                };
                self.folders = std::mem::take(items);
                self.archived = strings(&b["archivedSessionIds"]).collect();
                self.pinned = strings(&b["pinnedSessionIds"]).collect();
            }
            "upsert" => {
                let entry = v["workspace"].take();
                if let Some(old) = self
                    .folders
                    .iter_mut()
                    .find(|f| f["workspaceId"] == entry["workspaceId"])
                {
                    *old = entry;
                } else {
                    self.folders.push(entry);
                }
            }
            "remove" => self
                .folders
                .retain(|f| f["workspaceId"] != v["workspaceId"]),
            "order" => {
                let order: HashMap<_, _> = strings(&v["workspaceIds"])
                    .enumerate()
                    .map(|(i, id)| (id, i))
                    .collect();
                self.folders.sort_by_key(|f| {
                    order
                        .get(s(&f["workspaceId"]))
                        .copied()
                        .unwrap_or(usize::MAX)
                });
            }
            "archived" => self.archived = strings(&v["archivedSessionIds"]).collect(),
            "pinned" => self.pinned = strings(&v["pinnedSessionIds"]).collect(),
            _ => return,
        }
        if self.current().is_none() {
            self.selected = self
                .folders
                .first()
                .map(|f| s(&f["workspaceId"]).to_string())
                .unwrap_or_default();
        }
    }
    pub fn current(&self) -> Option<&Value> {
        self.folders
            .iter()
            .find(|f| f["workspaceId"] == self.selected)
    }
    pub fn entries(&self, sessions: &[Value], query: &str) -> Vec<Entry> {
        let mut visible = HashMap::new();
        for (i, v) in sessions.iter().enumerate() {
            let id = s(&v["sessionId"]);
            if !self.archived.contains(id)
                && (query.is_empty()
                    || ["title", "cwd", "sessionId"]
                        .iter()
                        .any(|key| s(&v[*key]).to_lowercase().contains(query)))
            {
                visible.insert(id, i);
            }
        }
        let mut rows = Vec::new();
        let mut group = |id: &str, title: &str, items: Vec<usize>| {
            if !self.flat {
                if !query.is_empty() && items.is_empty() {
                    return;
                }
                rows.push(Entry::Folder(id.into(), title.into()));
                if query.is_empty() && self.collapsed.contains(id) {
                    return;
                }
            }
            rows.extend(items.into_iter().map(Entry::Session));
        };
        let pinned: Vec<_> = self
            .pinned
            .iter()
            .filter_map(|id| visible.remove(id.as_str()))
            .collect();
        if !pinned.is_empty() {
            group("pins", "已置顶", pinned);
        }
        if !self.flat {
            for f in &self.folders {
                let items = strings(&f["sessionIds"])
                    .filter_map(|id| visible.remove(id.as_str()))
                    .collect();
                group(s(&f["workspaceId"]), s(&f["title"]), items);
            }
        }
        let mut rest: Vec<_> = visible.into_values().collect();
        rest.sort_unstable();
        if !rest.is_empty() || self.folders.is_empty() {
            group("", "未分组", rest);
        }
        rows
    }
}

#[test]
fn workspace_order_and_visibility() {
    use serde_json::json;
    let mut reg = Registry::default();
    reg.apply(json!({"type":"baseline","value":{"items":[{"workspaceId":"w","title":"dev","sessionIds":["a","b","c"]}],"pinnedSessionIds":["b"],"archivedSessionIds":["a"]}}));
    let sessions = ["a", "b", "c", "d"].map(|id| json!({"sessionId":id}));
    let indices = |r: &Registry, q: &str| {
        r.entries(&sessions, q)
            .into_iter()
            .filter_map(|e| match e {
                Entry::Session(i) => Some(i),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(indices(&reg, ""), vec![1, 2, 3]);
    reg.collapsed.insert("w".into());
    assert_eq!(indices(&reg, ""), vec![1, 3]);
    assert_eq!(indices(&reg, "c"), vec![2]);
    reg.apply(json!({"type":"archived","archivedSessionIds":["b"]}));
    reg.flat = true;
    assert_eq!(indices(&reg, ""), vec![0, 2, 3]);
}
