//! Mirror the Harness workspace stream. Only rebuild the flat sidebar index
//! when the registry, session catalog or search changes, never on a token.
use crate::timeline::s;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};

const CONFLICT: &str = "工作区目录已变更，请返回后重新编辑";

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
    base: DirectoryBase,
}

#[derive(Clone)]
struct DirectoryBase {
    workspace: String,
    original: Value,
}

impl DirectoryBase {
    fn matches(&self, registry: &Registry) -> bool {
        registry
            .folders
            .iter()
            .find(|f| f["workspaceId"] == self.workspace)
            .and_then(|f| registry.environment(f))
            == Some(&self.original)
    }
}

// The registry owns the only strong reference, independently of whether the
// editor is still open. Losing the baseline permanently revokes a queued write.
pub struct DirectoryWrite {
    base: Weak<DirectoryBase>,
    args: Value,
}

impl DirectoryWrite {
    pub fn into_request(self) -> anyhow::Result<Value> {
        anyhow::ensure!(self.base.upgrade().is_some(), CONFLICT);
        Ok(self.args)
    }
}

impl DirectoryEdit {
    pub fn request(&self, registry: &Registry) -> anyhow::Result<Value> {
        anyhow::ensure!(self.base.matches(registry), CONFLICT);
        anyhow::ensure!(!self.paths.is_empty(), "需保留至少一个目录");
        let resources: Vec<_> = self
            .paths
            .iter()
            .map(|p| json!({"kind":"dir","path":p}))
            .collect();
        Ok(
            json!({"request":{"environmentId":self.base.original["environmentId"],"resources":resources}}),
        )
    }
}

#[derive(Default)]
pub struct Registry {
    pub folders: Vec<Value>,
    environments: HashMap<String, Value>,
    pending: Option<Arc<DirectoryBase>>,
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
            // A delayed follow echo may predate an already applied receipt.
            // Harness emits UTC timestamps using Date.toISOString().
            if let Some(current) = self.environments.get(id)
                && let (Some(old), Some(new)) = (
                    current["updatedAt"].as_str(),
                    environment["updatedAt"].as_str(),
                )
                && new < old
            {
                return;
            }
            self.environments.insert(id.to_owned(), environment);
        }
    }

    pub fn prepare_save(&mut self, edit: &DirectoryEdit) -> anyhow::Result<DirectoryWrite> {
        let args = edit.request(self)?;
        let base = Arc::new(edit.base.clone());
        let write = DirectoryWrite {
            base: Arc::downgrade(&base),
            args,
        };
        self.pending = Some(base);
        Ok(write)
    }

    pub fn invalidate_save(&mut self) {
        self.pending = None;
    }

    pub fn finish_save(&mut self, receipt: &Value) {
        // If follow changed or removed the target first, that stream owns it.
        // Otherwise install the HTTP result before another edit can begin.
        if let Some(base) = self.pending.take()
            && receipt["environmentId"] == base.original["environmentId"]
        {
            self.set_environment(receipt.clone());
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
            base: DirectoryBase {
                workspace: workspace.into(),
                original: env.clone(),
            },
        })
    }

    pub fn for_session(&self, id: &str) -> Option<&Value> {
        self.folders.get(*self.membership.get(id)?)
    }

    // The server excludes archived sessions from search. Only a change in
    // membership invalidates a search, not a reordered or repeated snapshot.
    fn set_archived(&mut self, ids: &Value) -> bool {
        let archived = strings(ids).collect();
        let changed = self.archived != archived;
        self.archived = archived;
        changed
    }

    pub fn apply(&mut self, mut v: Value) -> bool {
        let mut archive_changed = false;
        match s(&v["type"]) {
            "replace" | "baseline" => {
                let b = &mut v["value"];
                let Some(items) = b["items"].as_array_mut() else {
                    return false;
                };
                self.folders = std::mem::take(items);
                self.environments.clear();
                for env in b["environments"].as_array_mut().into_iter().flatten() {
                    self.set_environment(env.take());
                }
                archive_changed = self.set_archived(&b["archivedSessionIds"]);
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
            "archived" => archive_changed = self.set_archived(&v["archivedSessionIds"]),
            "pinned" => self.pinned = strings(&v["pinnedSessionIds"]).collect(),
            _ => return false,
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|base| !base.matches(self))
        {
            self.invalidate_save();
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
        archive_changed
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

#[cfg(test)]
mod tests {
    use super::*;

    fn environment(paths: &[&str], version: u8) -> Value {
        let resources: Vec<_> = paths
            .iter()
            .map(|p| json!({"kind":"dir","path":p}))
            .collect();
        json!({"environmentId":"e","resources":resources,
               "updatedAt":format!("2027-01-01T00:00:00.{version:03}Z")})
    }

    fn setup() -> (Registry, DirectoryEdit) {
        let mut reg = Registry::default();
        reg.apply(json!({"type":"baseline","value":{
            "items":[{"workspaceId":"w","defaultEnvironmentId":"e"}],
            "environments":[environment(&["A","B","C"],1)]
        }}));
        let mut edit = reg.edit("w").unwrap();
        edit.paths.swap(0, 1);
        (reg, edit)
    }

    #[test]
    fn conflict_before_save_or_while_queued_revokes_the_write() {
        for change in [
            json!({"type":"environment","environment":environment(&["A","B"],2)}),
            json!({"type":"environmentRemoved","environmentId":"e"}),
            json!({"type":"upsert","workspace":{"workspaceId":"w","defaultEnvironmentId":"new"}}),
            json!({"type":"remove","workspaceId":"w"}),
            json!({"type":"replace","value":{"items":[]}}),
        ] {
            let (mut reg, edit) = setup();
            let queued = reg.prepare_save(&edit).unwrap();
            reg.apply(change);
            assert!(reg.prepare_save(&edit).is_err());
            assert!(queued.into_request().is_err());
            reg.finish_save(&environment(&["B", "A", "C"], 3));
            assert!(!reg.edit("w").is_some_and(|e| e.paths == ["B", "A", "C"]));
        }
        let (mut reg, edit) = setup();
        let queued = reg.prepare_save(&edit).unwrap();
        reg.invalidate_save(); // Losing the subscription also revokes the write.
        assert!(queued.into_request().is_err());
    }

    #[test]
    fn either_receipt_order_preserves_main_directory_on_next_save() {
        for follow_first in [false, true] {
            let (mut reg, edit) = setup();
            let queued = reg.prepare_save(&edit).unwrap();
            drop(edit);
            reg.apply(json!({"type":"environment","environment":{"environmentId":"other"}}));
            let first = environment(&["B", "A", "C"], 2);
            assert_eq!(
                queued.into_request().unwrap()["request"]["resources"],
                first["resources"]
            );
            let echo = json!({"type":"environment","environment":first});
            if follow_first {
                reg.apply(echo.clone());
            }
            reg.finish_save(&first);
            let mut second = reg.edit("w").unwrap();
            assert_eq!(second.paths.pop().unwrap(), "C");
            let args = reg.prepare_save(&second).unwrap().into_request().unwrap();
            let saved = environment(&["B", "A"], 3);
            assert_eq!(args["request"]["resources"], saved["resources"]);
            reg.finish_save(&saved);
            reg.apply(echo); // A delayed first echo must not undo the second receipt.
            assert_eq!(reg.edit("w").unwrap().paths, ["B", "A"]);
        }
    }

    #[test]
    fn unchanged_receipt_needs_no_echo_and_late_receipt_cannot_overwrite_follow() {
        let (mut reg, _) = setup();
        let unchanged = reg.edit("w").unwrap();
        reg.prepare_save(&unchanged)
            .unwrap()
            .into_request()
            .unwrap();
        reg.finish_save(&environment(&["A", "B", "C"], 1));
        assert!(reg.pending.is_none());
        let mut edit = reg.edit("w").unwrap();
        edit.paths.swap(0, 1);
        reg.prepare_save(&edit).unwrap().into_request().unwrap();
        reg.apply(json!({"type":"environment","environment":environment(&["B","A","C"],2)}));
        reg.apply(json!({"type":"environment","environment":environment(&["B","A"],3)}));
        reg.finish_save(&environment(&["B", "A", "C"], 2));
        assert_eq!(reg.edit("w").unwrap().paths, ["B", "A"]);
    }

    #[test]
    fn archive_search_refresh_depends_on_membership() {
        let mut reg = Registry::default();
        assert!(reg.apply(json!({"type":"archived","archivedSessionIds":["b","a"]})));
        assert!(
            !reg.apply(
                json!({"type":"replace","value":{"items":[],"archivedSessionIds":["a","b"]}})
            )
        );
        assert!(!reg.apply(json!({"type":"pinned","pinnedSessionIds":["c"]})));
        assert!(reg.apply(json!({"type":"archived","archivedSessionIds":["b"]})));
        assert!(reg.apply(json!({"type":"baseline","value":{"items":[],"archivedSessionIds":[]}})));
    }
}
