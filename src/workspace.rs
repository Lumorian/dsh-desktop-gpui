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
    revision: u64,
}

impl DirectoryBase {
    fn id(&self) -> &str {
        s(&self.original["environmentId"])
    }

    fn matches(&self, registry: &Registry) -> bool {
        registry.ready
            && !registry.verify.contains(self.id())
            && registry.versions.get(self.id()) == Some(&self.revision)
            && registry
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
    permit: Weak<()>,
    args: Value,
}

impl DirectoryWrite {
    pub fn into_request(self) -> anyhow::Result<Value> {
        anyhow::ensure!(self.permit.upgrade().is_some(), CONFLICT);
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

struct Saving {
    base: DirectoryBase,
    // Only controls dispatch. A revoked write may already be in flight.
    permit: Option<Arc<()>>,
}

#[derive(Default)]
pub struct Registry {
    pub folders: Vec<Value>,
    pub ready: bool,
    environments: HashMap<String, Value>,
    saving: Option<Saving>,
    // Confirmed by a receipt or a fresh read, ahead of the ordered stream.
    // Keep the last stream value separate until we see the matching echo.
    awaiting: HashMap<String, Value>,
    // Issue unique tokens for reads and invalidations. Only compare a draft
    // or snapshot with its own environment's last invalidation.
    revision: u64,
    versions: HashMap<String, u64>,
    verify: HashSet<String>,
    checking: Option<u64>,
    // The passive read may see a deletion before the main stream does.
    missing: HashSet<String>,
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
        let Some(id) = environment["environmentId"].as_str() else {
            return;
        };
        if self.missing.contains(id) {
            return;
        }
        // updatedAt is a wall clock. Never use it to order follow frames.
        if self.verify.contains(id) {
            // A baseline already in flight may have missed this change.
            self.require_sync(id);
        } else if let Some(saved) = self.awaiting.get(id) {
            if saved == &environment {
                self.awaiting.remove(id);
            } else {
                // Could be an older echo or a concurrent edit. Invalidate
                // drafts and queued saves before asking for a fresh baseline.
                self.require_sync(id);
            }
        } else if !self.versions.contains_key(id) {
            self.invalidate(id);
        }
        self.environments.insert(id.to_owned(), environment);
    }

    pub fn prepare_save(&mut self, edit: &DirectoryEdit) -> anyhow::Result<DirectoryWrite> {
        anyhow::ensure!(!self.saving(), "正在保存工作区目录");
        let args = edit.request(self)?;
        let permit = Arc::new(());
        let write = DirectoryWrite {
            permit: Arc::downgrade(&permit),
            args,
        };
        self.saving = Some(Saving {
            base: edit.base.clone(),
            permit: Some(permit),
        });
        Ok(write)
    }

    fn revoke(&mut self) {
        if let Some(save) = &mut self.saving {
            save.permit = None;
        }
    }

    pub fn cancel_save(&mut self) {
        self.saving = None;
    }

    pub fn saving(&self) -> bool {
        self.saving.is_some()
    }

    pub fn offline(&mut self) {
        self.ready = false;
        self.revoke();
        // Preserve the last confirmed display until the next baseline, but
        // revoke even drafts whose resources are identical after reconnect.
        self.environments.extend(self.awaiting.drain());
        self.versions.clear();
        self.verify.clear();
        self.checking = None;
    }

    pub fn unknown_save(&mut self) {
        if let Some(save) = self.saving.take()
            && self.environments.contains_key(save.base.id())
        {
            // The host may have committed even though the response was lost.
            self.require_sync(save.base.id());
        }
    }

    pub fn finish_save(&mut self, receipt: &Value) {
        let Some(save) = self.saving.take() else {
            return;
        };
        let id = save.base.id();
        let Some(current) = self.environments.get(id) else {
            return;
        };
        if !self
            .folders
            .iter()
            .any(|f| f["workspaceId"] == save.base.workspace && f["defaultEnvironmentId"] == id)
        {
            return;
        }
        if current == receipt
            && self.versions.get(id) == Some(&save.base.revision)
            && !self.awaiting.contains_key(id)
        {
            return; // Follow already caught up, or the save was a no-op.
        }
        if save.permit.is_none()
            || receipt["environmentId"] != id
            || !receipt["resources"].is_array()
        {
            // Don't undo a later change, or trust a baseline acquired before
            // the write completed on a replacement subscription.
            self.require_sync(id);
            return;
        }
        // Uninterrupted, unchanged feed. Show the result until its echo.
        self.awaiting.insert(id.to_owned(), receipt.clone());
    }

    fn invalidate(&mut self, id: &str) {
        self.revision += 1;
        self.versions.insert(id.to_owned(), self.revision);
    }

    fn require_sync(&mut self, id: &str) {
        self.verify.insert(id.to_owned());
        self.invalidate(id);
        if self
            .saving
            .as_ref()
            .is_some_and(|save| save.base.id() == id)
        {
            self.revoke();
        }
    }

    pub fn refresh_check(&mut self) {
        // The worker cancels the previous passive peer when a new read starts.
        self.checking = None;
    }

    pub fn needs_check(&self) -> bool {
        !self.verify.is_empty()
    }

    pub fn start_check(&mut self) -> Option<u64> {
        if !self.ready || self.checking.is_some() || self.saving() || !self.needs_check() {
            return None;
        }
        self.revision += 1;
        self.checking = Some(self.revision);
        Some(self.revision)
    }

    pub fn finish_check(
        &mut self,
        revision: u64,
        snapshot: anyhow::Result<Value>,
    ) -> anyhow::Result<bool> {
        if self.checking != Some(revision) {
            return Ok(false); // Superseded or disconnected. Ignore even errors.
        }
        self.checking = None;
        let ready: Vec<_> = self
            .verify
            .iter()
            .filter(|id| self.versions[*id] < revision)
            .cloned()
            .collect();
        if ready.is_empty() || (snapshot.is_err() && ready.len() < self.verify.len()) {
            // Even if the old read failed, newer changes haven't had a
            // confirmation attempt yet. Request one covering them as well.
            return Ok(true);
        }
        let snapshot = snapshot?;
        // Only reconcile affected environments. A one-shot read must never
        // roll back unrelated membership, archive, or pin updates.
        for id in ready {
            self.verify.remove(&id);
            self.awaiting.remove(&id);
            let fresh = snapshot["environments"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|env| env["environmentId"] == id);
            if let Some(fresh) = fresh {
                if let Some(current) = self.environments.get(&id)
                    && current != fresh
                {
                    self.awaiting.insert(id, fresh.clone());
                }
            } else {
                self.environments.remove(&id);
                self.versions.remove(&id);
                self.missing.insert(id);
            }
        }
        Ok(true)
    }

    pub fn environment(&self, folder: &Value) -> Option<&Value> {
        let id = folder["defaultEnvironmentId"].as_str()?;
        self.awaiting.get(id).or_else(|| self.environments.get(id))
    }

    pub fn syncing(&self, folder: &Value) -> bool {
        self.verify.contains(s(&folder["defaultEnvironmentId"]))
    }

    pub fn checking(&self) -> bool {
        self.checking.is_some()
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
        } else if self.missing.contains(s(&folder["defaultEnvironmentId"])) {
            Vec::new()
        } else {
            // External 0.3 hosts and the workspace/create receipt provide just the main path.
            folder["path"].as_str().into_iter().collect()
        }
    }

    pub fn edit(&self, workspace: &str) -> Option<DirectoryEdit> {
        if !self.ready || self.saving() {
            return None;
        }
        let folder = self
            .folders
            .iter()
            .find(|f| f["workspaceId"] == workspace)?;
        if self.syncing(folder) {
            return None;
        }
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
                revision: *self.versions.get(s(&env["environmentId"]))?,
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
                let new_stream = !self.ready || v["type"] == "baseline";
                let b = &mut v["value"];
                let Some(items) = b["items"].as_array_mut() else {
                    return false;
                };
                self.ready = true;
                if new_stream {
                    self.missing.clear();
                }
                self.folders = std::mem::take(items);
                self.environments.clear();
                for env in b["environments"].as_array_mut().into_iter().flatten() {
                    self.set_environment(env.take());
                }
                self.awaiting
                    .retain(|id, _| self.environments.contains_key(id));
                self.versions
                    .retain(|id, _| self.environments.contains_key(id));
                self.verify.retain(|id| self.environments.contains_key(id));
                archive_changed = self.set_archived(&b["archivedSessionIds"]);
                self.pinned = strings(&b["pinnedSessionIds"]).collect();
            }
            "environment" => self.set_environment(v["environment"].take()),
            "environmentRemoved" => {
                let id = s(&v["environmentId"]);
                self.verify.remove(id);
                self.versions.remove(id);
                self.missing.remove(id);
                self.awaiting.remove(id);
                self.environments.remove(id);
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
            .saving
            .as_ref()
            .is_some_and(|save| save.permit.is_some() && !save.base.matches(self))
        {
            self.revoke();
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

    fn snapshot(env: &Value) -> Value {
        json!({"items":[{"workspaceId":"w","defaultEnvironmentId":"e"}],"environments":[env]})
    }

    fn confirm(reg: &mut Registry, fresh: &Value) {
        assert!(reg.edit("w").is_none());
        let revision = reg.start_check().unwrap();
        assert!(reg.start_check().is_none());
        reg.finish_check(revision, Ok(snapshot(fresh))).unwrap();
        assert!(reg.verify.is_empty());
    }

    #[test]
    fn lost_receipt_invalidates_the_draft_even_if_the_snapshot_is_unchanged() {
        for committed in [false, true] {
            let (mut reg, _) = setup();
            let mut edit = reg.edit("w").unwrap();
            edit.paths.pop();
            reg.prepare_save(&edit).unwrap().into_request().unwrap();
            reg.unknown_save();
            assert!(reg.prepare_save(&edit).is_err());
            let saved = environment(&["A", "B"], 2);
            confirm(
                &mut reg,
                if committed {
                    &saved
                } else {
                    &edit.base.original
                },
            );
            assert!(reg.prepare_save(&edit).is_err());
            let mut next = reg.edit("w").unwrap();
            next.paths.swap(0, 1);
            let request = reg.prepare_save(&next).unwrap().into_request().unwrap();
            let expected = if committed {
                &["B", "A"][..]
            } else {
                &["B", "A", "C"][..]
            };
            assert_eq!(
                request["request"]["resources"],
                environment(expected, 0)["resources"]
            );
        }
    }

    #[test]
    fn delayed_echo_does_not_invalidate_an_unrelated_draft_or_queued_save() {
        for queued in [false, true] {
            let (mut reg, edit) = setup();
            let mut other = environment(&["D", "E"], 1);
            other["environmentId"] = json!("other");
            reg.apply(json!({"type":"environment","environment":other}));
            reg.apply(json!({"type":"upsert","workspace":{"workspaceId":"y","defaultEnvironmentId":"other"}}));
            let saved = environment(&["B", "A", "C"], 2);
            reg.prepare_save(&edit).unwrap().into_request().unwrap();
            reg.finish_save(&saved);
            let mut y = reg.edit("y").unwrap();
            y.paths.swap(0, 1);
            let write = queued.then(|| reg.prepare_save(&y).unwrap());
            reg.apply(json!({"type":"environment","environment":edit.base.original}));
            assert!(y.request(&reg).is_ok());
            if let Some(write) = write {
                assert_eq!(write.into_request().unwrap(), y.request(&reg).unwrap());
                reg.cancel_save();
            }
            assert!(reg.edit("y").is_some());
            confirm(&mut reg, &saved);
            let request = reg.prepare_save(&y).unwrap().into_request().unwrap();
            assert_eq!(request["request"]["environmentId"], "other");
            assert_eq!(
                request["request"]["resources"],
                environment(&["E", "D"], 0)["resources"]
            );
        }
    }

    #[test]
    fn failed_read_cannot_strand_a_later_save_in_another_environment() {
        let (mut reg, edit) = setup();
        let mut other = environment(&["D", "E"], 1);
        other["environmentId"] = json!("other");
        reg.apply(json!({"type":"environment","environment":other}));
        reg.apply(
            json!({"type":"upsert","workspace":{"workspaceId":"y","defaultEnvironmentId":"other"}}),
        );
        reg.prepare_save(&edit).unwrap().into_request().unwrap();
        reg.unknown_save();
        let first = reg.start_check().unwrap();
        let y = reg.edit("y").unwrap();
        reg.prepare_save(&y).unwrap().into_request().unwrap();
        reg.unknown_save();
        assert!(
            reg.finish_check(first, Err(anyhow::anyhow!("timeout")))
                .unwrap()
        );
        let retry = reg.start_check().unwrap();
        assert!(
            reg.finish_check(retry, Err(anyhow::anyhow!("timeout")))
                .is_err()
        );
        assert!(reg.edit("w").is_none() && reg.edit("y").is_none());
        let manual = reg.start_check().unwrap();
        let fresh = json!({"environments":[edit.base.original, other]});
        assert!(reg.finish_check(manual, Ok(fresh)).unwrap());
        assert!(reg.edit("w").is_some() && reg.edit("y").is_some());
        assert!(reg.start_check().is_none());
    }

    #[test]
    fn confirmed_deletion_blocks_delayed_updates_until_remove_or_reconnect() {
        for reconnect in [false, true] {
            let (mut reg, edit) = setup();
            reg.prepare_save(&edit).unwrap().into_request().unwrap();
            reg.unknown_save();
            let check = reg.start_check().unwrap();
            reg.finish_check(check, Ok(json!({"items":[], "environments":[]})))
                .unwrap();
            let old = &edit.base.original;
            for frame in [
                json!({"type":"upsert","workspace":{"workspaceId":"w","defaultEnvironmentId":"e","path":"A"}}),
                json!({"type":"environment","environment":old}),
                json!({"type":"replace","value":snapshot(old)}),
            ] {
                reg.apply(frame);
                assert!(reg.directories(&reg.folders[0]).is_empty());
                assert!(reg.edit("w").is_none());
                assert!(reg.prepare_save(&edit).is_err());
            }
            if reconnect {
                reg.offline();
                reg.apply(json!({"type":"baseline","value":snapshot(old)}));
            } else {
                reg.apply(json!({"type":"environmentRemoved","environmentId":"e"}));
                assert!(reg.edit("w").is_none());
                reg.apply(json!({"type":"environment","environment":old}));
            }
            assert!(reg.edit("w").is_some());
            assert!(reg.prepare_save(&edit).is_err());
        }
    }

    #[test]
    fn offline_preserves_confirmed_display_and_discards_late_reads() {
        let (mut reg, edit) = setup();
        let saved = environment(&["B", "A"], 2);
        reg.prepare_save(&edit).unwrap().into_request().unwrap();
        reg.finish_save(&saved);
        let draft = reg.edit("w").unwrap();
        reg.apply(json!({"type":"environment","environment":edit.base.original}));
        let first = reg.start_check().unwrap();
        reg.refresh_check();
        let retry = reg.start_check().unwrap();
        assert_ne!(first, retry);
        reg.finish_check(first, Ok(snapshot(&edit.base.original)))
            .unwrap();
        assert!(reg.edit("w").is_none());
        reg.offline();
        assert_eq!(reg.directories(&reg.folders[0]), ["B", "A"]);
        assert!(reg.edit("w").is_none());
        reg.apply(json!({"type":"baseline","value":snapshot(&saved)}));
        reg.finish_check(retry, Ok(snapshot(&edit.base.original)))
            .unwrap();
        assert_eq!(reg.edit("w").unwrap().paths, ["B", "A"]);
        assert!(reg.prepare_save(&draft).is_err());
    }

    #[test]
    fn conflict_before_save_or_while_queued_revokes_the_write() {
        for change in [
            json!({"type":"environment","environment":environment(&["A","B"],2)}),
            json!({"type":"environment","environment":environment(&["A","B"],1)}),
            json!({"type":"environment","environment":environment(&["A","B"],0)}),
            json!({"type":"environment","environment":environment(&["A","B","C"],2)}),
            json!({"type":"environmentRemoved","environmentId":"e"}),
            json!({"type":"upsert","workspace":{"workspaceId":"w","defaultEnvironmentId":"new"}}),
            json!({"type":"remove","workspaceId":"w"}),
            json!({"type":"replace","value":{"items":[]}}),
        ] {
            let (mut reg, edit) = setup();
            let queued = reg.prepare_save(&edit).unwrap();
            reg.apply(change);
            assert!(edit.request(&reg).is_err());
            assert!(queued.into_request().is_err());
            reg.cancel_save();
            assert!(reg.verify.is_empty());
        }
        let (mut reg, edit) = setup();
        let queued = reg.prepare_save(&edit).unwrap();
        reg.offline(); // Losing the subscription also revokes the write.
        reg.apply(json!({"type":"baseline","value":snapshot(&edit.base.original)}));
        assert!(edit.request(&reg).is_err());
        assert!(queued.into_request().is_err());
        reg.cancel_save();
        assert!(reg.edit("w").is_some());
    }

    #[test]
    fn earlier_update_or_resubscribe_cannot_hide_a_successful_removal() {
        for order in ["earlier", "resubscribe", "late baseline"] {
            let (mut reg, _) = setup();
            let mut edit = reg.edit("w").unwrap();
            edit.paths.pop();
            reg.prepare_save(&edit).unwrap().into_request().unwrap();
            let previous = environment(&["A", "B", "C"], 2);
            let saved = environment(&["A", "B"], 0);
            let baseline = json!({"type":"baseline","value":snapshot(&previous)});
            if order == "earlier" {
                reg.apply(json!({"type":"environment","environment":previous}));
            } else {
                reg.offline();
                if order == "resubscribe" {
                    reg.apply(baseline.clone());
                }
            }
            reg.finish_save(&saved);
            if order == "late baseline" {
                reg.apply(baseline);
            }
            confirm(&mut reg, &saved);
            let mut next = reg.edit("w").unwrap();
            next.paths.swap(0, 1);
            assert_eq!(
                next.request(&reg).unwrap()["request"]["resources"],
                environment(&["B", "A"], 0)["resources"]
            );
        }
    }

    #[test]
    fn late_receipts_and_snapshots_cannot_resurrect_a_removed_environment() {
        for removed_first in [true, false] {
            let (mut reg, edit) = setup();
            let saved = environment(&["B", "A", "C"], 2);
            reg.prepare_save(&edit).unwrap().into_request().unwrap();
            let removed = json!({"type":"environmentRemoved","environmentId":"e"});
            if removed_first {
                reg.apply(removed);
                reg.finish_save(&saved);
            } else {
                reg.finish_save(&saved);
                reg.apply(json!({"type":"replace","value":snapshot(&edit.base.original)}));
                let revision = reg.start_check().unwrap();
                reg.apply(removed);
                reg.finish_check(revision, Ok(snapshot(&saved))).unwrap();
            }
            assert!(reg.verify.is_empty());
            assert!(reg.edit("w").is_none());
        }
    }

    #[test]
    fn conflicting_replace_revokes_a_second_write_and_stale_check_is_retried() {
        let (mut reg, edit) = setup();
        reg.prepare_save(&edit).unwrap().into_request().unwrap();
        let saved = environment(&["B", "A", "C"], 2);
        reg.finish_save(&saved);
        let second = reg.edit("w").unwrap();
        let queued = reg.prepare_save(&second).unwrap();
        reg.apply(json!({"type":"replace","value":snapshot(&edit.base.original)}));
        assert!(queued.into_request().is_err());
        reg.cancel_save();
        let check = reg.start_check().unwrap();
        let later = environment(&["B", "A"], 0);
        reg.apply(json!({"type":"environment","environment":later}));
        reg.apply(json!({"type":"pinned","pinnedSessionIds":["s"]}));
        reg.finish_check(check, Ok(snapshot(&saved))).unwrap();
        let retry = reg.start_check().unwrap();
        assert!(
            reg.finish_check(retry, Err(anyhow::anyhow!("timeout")))
                .is_err()
        );
        confirm(&mut reg, &later);
        assert_eq!(reg.pinned, ["s"]);
        assert!(second.request(&reg).is_err());
        assert_eq!(reg.edit("w").unwrap().paths, ["B", "A"]);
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
            confirm(&mut reg, &saved);
            assert_eq!(reg.edit("w").unwrap().paths, ["B", "A"]);
            reg.apply(json!({"type":"environment","environment":saved}));
            reg.apply(json!({"type":"environment","environment":environment(&["A"],0)}));
            assert_eq!(reg.edit("w").unwrap().paths, ["A"]);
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
        assert!(reg.saving.is_none());
        assert!(reg.awaiting.is_empty());
        let mut edit = reg.edit("w").unwrap();
        edit.paths.swap(0, 1);
        reg.prepare_save(&edit).unwrap().into_request().unwrap();
        reg.apply(json!({"type":"environment","environment":environment(&["B","A","C"],2)}));
        let later = environment(&["B", "A"], 1);
        reg.apply(json!({"type":"environment","environment":later}));
        reg.finish_save(&environment(&["B", "A", "C"], 2));
        confirm(&mut reg, &later);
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
