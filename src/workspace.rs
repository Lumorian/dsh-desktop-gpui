//! Mirror the Harness workspace stream. Only rebuild the flat sidebar index
//! when the registry, session catalog or search changes, never on a token.
use crate::timeline::s;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

#[derive(Clone)]
pub enum Entry {
    Folder(String, String),
    Session(usize),
}

// The Host replaces an environment's whole resource list. Refuse to overwrite
// a newer list observed on workspace/follow, including a change of main folder.
pub struct DirectoryEdit {
    pub token: uuid::Uuid,
    pub title: String,
    pub paths: Vec<String>,
    workspace: String,
    original: Value,
}

impl DirectoryEdit {
    pub fn request(&self, registry: &Registry) -> anyhow::Result<Value> {
        let current = registry
            .folders
            .iter()
            .find(|f| f["workspaceId"] == self.workspace)
            .and_then(|f| registry.environment(f));
        anyhow::ensure!(
            current == Some(&self.original),
            "工作区目录已变更，请返回后重新编辑"
        );
        anyhow::ensure!(!self.paths.is_empty(), "需保留至少一个目录");
        let resources: Vec<_> = self
            .paths
            .iter()
            .map(|p| json!({"kind":"dir","path":p}))
            .collect();
        Ok(
            json!({"request":{"environmentId":self.original["environmentId"],"resources":resources}}),
        )
    }
}

#[derive(Default)]
pub struct Registry {
    pub folders: Vec<Value>,
    environments: HashMap<String, Value>,
    membership: HashMap<String, usize>,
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
    fn set_environment(&mut self, environment: Value) {
        if let Some(id) = environment["environmentId"].as_str() {
            self.environments.insert(id.to_owned(), environment);
        }
    }

    pub fn environment(&self, folder: &Value) -> Option<&Value> {
        self.environments
            .get(folder["defaultEnvironmentId"].as_str()?)
    }

    pub fn directories<'a>(&'a self, folder: &'a Value) -> Vec<&'a str> {
        if let Some(env) = self.environment(folder) {
            env["resources"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|item| item["kind"] == "dir")
                .filter_map(|item| item["path"].as_str())
                .collect()
        } else {
            // External 0.3 hosts and the workspace/create receipt provide just the main path.
            folder["path"].as_str().into_iter().collect()
        }
    }

    pub fn edit(&self, workspace: &str) -> Option<DirectoryEdit> {
        let folder = self
            .folders
            .iter()
            .find(|f| f["workspaceId"] == workspace)?;
        let env = self.environment(folder)?;
        let paths = self.directories(folder);
        // Never drop resource kinds introduced by a newer external host.
        if paths.is_empty() || paths.len() != env["resources"].as_array()?.len() {
            return None;
        }
        Some(DirectoryEdit {
            token: uuid::Uuid::new_v4(),
            title: s(&folder["title"]).into(),
            paths: paths.into_iter().map(str::to_owned).collect(),
            workspace: workspace.into(),
            original: env.clone(),
        })
    }

    pub fn for_session(&self, id: &str) -> Option<&Value> {
        self.folders.get(*self.membership.get(id)?)
    }

    pub fn apply(&mut self, mut v: Value) {
        match s(&v["type"]) {
            "replace" | "baseline" => {
                let b = &mut v["value"];
                let Some(items) = b["items"].as_array_mut() else {
                    return;
                };
                self.folders = std::mem::take(items);
                self.environments.clear();
                for env in b["environments"].as_array_mut().into_iter().flatten() {
                    self.set_environment(env.take());
                }
                self.archived = strings(&b["archivedSessionIds"]).collect();
                self.pinned = strings(&b["pinnedSessionIds"]).collect();
            }
            "environment" => self.set_environment(v["environment"].take()),
            "environmentRemoved" => {
                self.environments.remove(s(&v["environmentId"]));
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
        if matches!(
            s(&v["type"]),
            "replace" | "baseline" | "upsert" | "remove" | "order"
        ) {
            self.membership.clear();
            for (index, folder) in self.folders.iter().enumerate() {
                self.membership
                    .extend(strings(&folder["sessionIds"]).map(|id| (id, index)));
            }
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
    pub fn entries(&self, sessions: &[Value], search: &crate::search::Search) -> Vec<Entry> {
        let query = search.query.to_lowercase();
        let mut in_folder = HashSet::new();
        if !query.is_empty() {
            for f in &self.folders {
                if s(&f["title"]).to_lowercase().contains(&query)
                    || self
                        .directories(f)
                        .iter()
                        .any(|p| p.to_lowercase().contains(&query))
                {
                    in_folder.extend(strings(&f["sessionIds"]));
                }
            }
        }
        let mut visible = HashMap::new();
        for (i, v) in sessions.iter().enumerate() {
            let id = s(&v["sessionId"]);
            if !self.archived.contains(id)
                && (query.is_empty()
                    || in_folder.contains(id)
                    || search.hits.contains_key(id)
                    || ["title", "cwd", "sessionId"]
                        .iter()
                        .any(|key| s(&v[*key]).to_lowercase().contains(&query)))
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
        let mut search = crate::search::Search::default();
        search.start(q, false);
        r.entries(&sessions, &search)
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

#[test]
fn environments_are_keyed_by_id_and_reset_on_replace() {
    use serde_json::json;
    let mut reg = Registry::default();
    let folders = json!([
        {"workspaceId":"w","path":"/root","title":"same","defaultEnvironmentId":"e","sessionIds":["a"]},
        {"workspaceId":"x","path":"/root","title":"same","defaultEnvironmentId":"other","sessionIds":["b"]}
    ]);
    let env = json!({"environmentId":"e","resources":[{"kind":"dir","path":"/root"},{"kind":"dir","path":"/Extra"}]});
    reg.apply(json!({"type":"baseline","value":{"items":folders, "environments":[env]}}));
    let sessions = ["a", "b"].map(|id| json!({"sessionId":id}));
    let mut search = crate::search::Search::default();
    search.start("extra", false);
    let indices = |reg: &Registry| {
        reg.entries(&sessions, &search)
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::Session(i) => Some(i),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(indices(&reg), [0]);
    assert_eq!(
        reg.directories(reg.for_session("a").unwrap()),
        ["/root", "/Extra"]
    );
    let mut draft = reg.edit("w").unwrap();
    draft.paths.swap(0, 1);
    let request = draft.request(&reg).unwrap();
    assert_eq!(request["request"]["environmentId"], "e");
    assert_eq!(request["request"]["resources"][0]["path"], "/Extra");
    reg.apply(json!({"type":"environment","environment":{"environmentId":"e","resources":[{"kind":"dir","path":"/another"}]}}));
    assert!(draft.request(&reg).is_err());
    reg.apply(json!({"type":"environmentRemoved","environmentId":"e"}));
    assert!(indices(&reg).is_empty());
    reg.apply(json!({"type":"environment","environment":env}));
    assert_eq!(indices(&reg), [0]);
    reg.apply(json!({"type":"replace","value":{"items":folders}}));
    assert!(reg.edit("w").is_none());
    assert!(indices(&reg).is_empty());
    search.hits.insert("b".into(), "found".into());
    assert!(
        reg.entries(&sessions, &search)
            .iter()
            .any(|e| matches!(e, Entry::Session(1)))
    );
    reg.apply(json!({"type":"archived","archivedSessionIds":["b"]}));
    assert!(reg.entries(&sessions, &search).is_empty());
}
