//! Mirror the Harness workspace stream. Only rebuild the flat sidebar index
//! when the registry, session catalog or search changes, never on a token.
use crate::timeline::s;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};

const CONFLICT: &str = "工作区目录已变更，请返回后重新编辑";
pub const RESELECT: &str = "工作区已不可用，请重新选择工作区";
pub const UNCONFIRMED: &str = "工作区目录尚未确认，请刷新或重新选择工作区";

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
    pub error: String,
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

struct Rejection {
    workspace: String,
    environment: String,
    message: String,
}

impl Rejection {
    fn matches(&self, base: &DirectoryBase) -> bool {
        self.workspace == base.workspace && self.environment == base.id()
    }
}

struct DirectoryCheck {
    revision: u64,
    // Only keep the previous value for environments that actually change
    // during the read. A reply from another socket may predate that change.
    prior: HashMap<String, Value>,
}

#[derive(PartialEq)]
enum Missing {
    Unconfirmed,
    AwaitingRemoval,
    Removed,
}

// Both the RPC reply and the ordered stream can introduce the first folder.
// Neither may assign a destination to text or an attachment already in progress.
pub fn can_auto_select(
    session: &str,
    pending: Option<&str>,
    text_len: usize,
    attached: bool,
) -> bool {
    session.is_empty() && pending.is_none() && text_len == 0 && !attached
}

#[derive(Default)]
pub struct Registry {
    pub folders: Vec<Value>,
    pub ready: bool,
    environments: HashMap<String, Value>,
    saving: Option<Saving>,
    rejections: Vec<Rejection>,
    // Confirmed by a receipt or a fresh read, ahead of the ordered stream.
    // Keep the last stream value separate until we see the matching echo.
    awaiting: HashMap<String, Value>,
    // A passive read can overtake even the first follow frame. These values
    // cannot establish membership or authorize an edit on their own.
    before_follow: HashMap<String, Value>,
    // Issue unique tokens for reads and invalidations. Only compare a draft
    // or snapshot with its own environment's last invalidation.
    revision: u64,
    versions: HashMap<String, u64>,
    verify: HashSet<String>,
    checking: Option<DirectoryCheck>,
    // The passive read may see a deletion before the main stream does.
    missing: HashMap<String, Missing>,
    membership: HashMap<String, usize>,
    pub selected: String,
    user_selected: bool,
    selection_version: u64,
    removed_during_init: Option<HashSet<String>>,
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
        if self.missing.get(id) == Some(&Missing::AwaitingRemoval) {
            return;
        }
        if !self.verify.contains(id) {
            self.missing.remove(id);
        }
        // updatedAt is a wall clock. Never use it to order follow frames.
        if self.verify.contains(id) {
            // A baseline already in flight may have missed this change. Keep
            // the snapshot seen before the first frame visible while the
            // verification is in progress instead of showing the stale frame.
            if let Some(seen) = self.before_follow.get(id)
                && seen != &environment
                && !self.environments.contains_key(id)
            {
                self.awaiting
                    .entry(id.to_owned())
                    .or_insert_with(|| seen.clone());
            }
            self.require_sync(id);
        } else if let Some(saved) = self.awaiting.get(id) {
            if saved == &environment {
                self.awaiting.remove(id);
            } else {
                // Could be an older echo or a concurrent edit. Invalidate
                // drafts and queued saves before asking for a fresh baseline.
                self.require_sync(id);
            }
        } else if let Some(seen) = self.before_follow.remove(id)
            && seen != environment
        {
            // Neither the first frame nor our earlier read is safe to edit
            // until a new read can be ordered after both.
            self.awaiting.insert(id.to_owned(), seen);
            self.require_sync(id);
        } else if !self.versions.contains_key(id) {
            self.invalidate(id);
        } else if let Some(check) = &mut self.checking
            && let Some(old) = self.environments.get(id)
            && old != &environment
        {
            check.prior.entry(id.into()).or_insert_with(|| old.clone());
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

    // A save outlives its editor. Keep a late rejection separate from chat
    // errors and from the status of background directory checks.
    pub fn reject_closed_save(&mut self, message: String) {
        if let Some(save) = self.saving.take() {
            self.rejections.retain(|r| !r.matches(&save.base));
            self.rejections.push(Rejection {
                environment: save.base.id().to_owned(),
                workspace: save.base.workspace,
                message,
            });
        }
    }

    pub fn rejection(&self) -> Option<&String> {
        self.rejections.last().map(|r| &r.message)
    }

    pub fn dismiss_rejection(&mut self) {
        self.rejections.pop();
    }

    pub fn saving(&self) -> bool {
        self.saving.is_some()
    }

    pub fn offline(&mut self) {
        self.ready = false;
        // A gap in follow also invalidates any default-workspace receipt.
        self.removed_during_init = None;
        self.revoke();
        // Preserve the last confirmed display until the next baseline, but
        // revoke even drafts whose resources are identical after reconnect.
        self.environments.extend(self.awaiting.drain());
        self.before_follow.clear();
        self.versions.clear();
        self.verify.clear();
        self.checking = None;
    }

    pub fn unknown_save(&mut self) {
        if let Some(save) = self.saving.take()
            && self.effective_environment(save.base.id()).is_some()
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
        if receipt["environmentId"] == id && receipt["resources"].is_array() {
            self.rejections.retain(|r| !r.matches(&save.base));
        }
        let Some(current) = self.effective_environment(id).cloned() else {
            return;
        };
        if !self
            .folders
            .iter()
            .any(|f| f["workspaceId"] == save.base.workspace && f["defaultEnvironmentId"] == id)
        {
            return;
        }
        if let Some(check) = &mut self.checking {
            check
                .prior
                .entry(id.into())
                .or_insert_with(|| save.base.original.clone());
        }
        if current == *receipt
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
        if self
            .saving
            .as_ref()
            .is_some_and(|save| save.base.id() == id)
        {
            self.revoke();
        }
    }

    fn require_sync(&mut self, id: &str) {
        self.verify.insert(id.to_owned());
        self.invalidate(id);
    }

    pub fn refresh_check(&mut self) {
        // The worker cancels the previous passive peer when a new read starts.
        self.checking = None;
        // A confirmed member can still show a snapshot-only environment until
        // its first follow frame arrives. A refresh must ask for that
        // environment too, otherwise a delayed frame leaves sending blocked.
        let provisional: Vec<_> = self
            .folders
            .iter()
            .filter_map(|folder| self.provisional_environment(folder))
            .map(|env| s(&env["environmentId"]).to_owned())
            .collect();
        for id in provisional {
            if !self.verify.contains(&id) {
                self.require_sync(&id);
            }
        }
    }

    pub fn needs_check(&self) -> bool {
        !self.verify.is_empty()
    }

    pub fn start_check(&mut self) -> Option<u64> {
        if !self.ready || self.checking.is_some() || self.saving() || !self.needs_check() {
            return None;
        }
        self.revision += 1;
        self.checking = Some(DirectoryCheck {
            revision: self.revision,
            prior: HashMap::new(),
        });
        Some(self.revision)
    }

    pub fn finish_check(
        &mut self,
        revision: u64,
        snapshot: anyhow::Result<Value>,
    ) -> anyhow::Result<bool> {
        let Some(check) = self.checking.take_if(|check| check.revision == revision) else {
            return Ok(false); // Superseded or disconnected. Ignore even errors.
        };
        if snapshot.is_err()
            && (self.verify.is_empty() || self.verify.iter().any(|id| self.versions[id] > revision))
        {
            // Even if the old read failed, newer changes haven't had a
            // confirmation attempt yet. Request one covering them as well.
            return Ok(true);
        }
        let snapshot = snapshot?;
        // The passive baseline covers all directory lists, even ones the
        // ordered workspace stream has not introduced yet.
        let mut fresh: HashMap<_, _> = snapshot["environments"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|env| (s(&env["environmentId"]).to_owned(), env))
            .collect();
        let affected: Vec<_> = self
            .versions
            .keys()
            .filter_map(|id| {
                let incoming = fresh.remove(id.as_str());
                (self.verify.contains(id) || incoming != self.effective_environment(id))
                    .then(|| (id.clone(), incoming))
            })
            .collect();
        for (id, incoming) in affected {
            if incoming.is_none() {
                // Even an ambiguous deletion must block new sessions until
                // a read covering the concurrent update clears it up.
                self.missing.insert(id.clone(), Missing::Unconfirmed);
            }
            if self.verify.contains(&id) && self.versions[&id] > revision {
                // Keep the snapshot for display as provisional evidence;
                // it still cannot authorize editing or sending.
                if let Some(env) = incoming {
                    fresh.insert(id.clone(), env);
                }
                continue; // A later lost receipt or invalidation needs its own read.
            }
            if !self.verify.remove(&id) {
                if incoming.is_some() && incoming == check.prior.get(&id) {
                    // The snapshot still shows the pre-update value.
                    continue;
                }
                if self.versions[&id] > revision || check.prior.contains_key(&id) {
                    // Cannot order a different value or deletion against a
                    // concurrent addition, follow update, or save receipt.
                    if let Some(env) = incoming {
                        fresh.insert(id.clone(), env);
                    }
                    self.require_sync(&id);
                    continue;
                }
                self.invalidate(&id);
            }
            self.awaiting.remove(&id);
            if let Some(env) = incoming {
                self.missing.remove(&id);
                if self.environments.get(&id) != Some(env) {
                    self.awaiting.insert(id, env.clone());
                }
            } else {
                self.environments.remove(&id);
                self.versions.remove(&id);
                self.missing.insert(id, Missing::AwaitingRemoval);
            }
        }
        // A second complete read may observe deletion before follow has
        // delivered the creation. Keep the same protection as for known IDs.
        for id in self.before_follow.keys() {
            if !self.versions.contains_key(id) && !fresh.contains_key(id.as_str()) {
                // Affected IDs were already consumed from fresh above.
                self.missing.insert(id.clone(), Missing::AwaitingRemoval);
            }
        }
        self.before_follow = fresh
            .into_iter()
            .filter(|(id, _)| !self.missing.contains_key(id.as_str()))
            .map(|(id, env)| (id, env.clone()))
            .collect();
        Ok(true)
    }

    fn effective_environment(&self, id: &str) -> Option<&Value> {
        self.awaiting.get(id).or_else(|| self.environments.get(id))
    }

    fn dir_paths(env: &Value) -> Vec<&str> {
        env["resources"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|item| item["kind"] == "dir")
            .filter_map(|item| item["path"].as_str())
            .collect()
    }

    // A confirmed member can receive a verified snapshot value before the
    // ordered stream introduces its environment. Surface it for display only;
    // membership and editing still require the follow frame.
    fn provisional_environment(&self, folder: &Value) -> Option<&Value> {
        let workspace = folder["workspaceId"].as_str()?;
        if !self.folders.iter().any(|f| f["workspaceId"] == workspace) {
            return None;
        }
        let id = folder["defaultEnvironmentId"].as_str()?;
        let saved = self.before_follow.get(id)?;
        if !self.environments.contains_key(id) && !self.awaiting.contains_key(id) {
            return Some(saved);
        }
        // A verified snapshot whose main directory disagrees with the stream
        // during a check is still displayable evidence, but sending must wait
        // for confirmation. Directory contents alone cannot block sending.
        let current = self.effective_environment(id)?;
        if self.verify.contains(id)
            && Self::dir_paths(saved).first() != Self::dir_paths(current).first()
        {
            return Some(saved);
        }
        None
    }

    fn main_directory_unconfirmed(&self, folder: &Value) -> bool {
        if self.provisional_environment(folder).is_some() {
            return true;
        }
        let Some(id) = folder["defaultEnvironmentId"].as_str() else {
            return false;
        };
        if !self.verify.contains(id) {
            return false;
        }
        let (Some(pending), Some(confirmed)) = (self.awaiting.get(id), self.environments.get(id))
        else {
            return false;
        };
        Self::dir_paths(pending).first() != Self::dir_paths(confirmed).first()
    }

    pub fn environment(&self, folder: &Value) -> Option<&Value> {
        self.effective_environment(folder["defaultEnvironmentId"].as_str()?)
    }

    pub fn syncing(&self, folder: &Value) -> bool {
        self.verify.contains(s(&folder["defaultEnvironmentId"]))
            || self.provisional_environment(folder).is_some()
    }

    pub fn checking(&self) -> bool {
        self.checking.is_some()
    }

    pub fn directories<'a>(&'a self, folder: &'a Value) -> Vec<&'a str> {
        if let Some(prov) = self.provisional_environment(folder)
            && self.verify.contains(s(&folder["defaultEnvironmentId"]))
        {
            Self::dir_paths(prov)
        } else if let Some(env) = self.environment(folder) {
            Self::dir_paths(env)
        } else if self.unavailable(folder) {
            Vec::new()
        } else if let Some(env) = self.provisional_environment(folder) {
            Self::dir_paths(env)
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
            error: String::new(),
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

    pub fn apply(&mut self, v: Value) -> bool {
        self.apply_with_selection(v, true)
    }

    pub fn apply_with_selection(&mut self, mut v: Value, can_select: bool) -> bool {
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
                    self.before_follow.clear();
                }
                if let Some(removed) = &mut self.removed_during_init {
                    let present: HashSet<_> = items.iter().map(|f| s(&f["workspaceId"])).collect();
                    for folder in &self.folders {
                        let id = s(&folder["workspaceId"]);
                        if !present.contains(id) {
                            removed.insert(id.to_owned());
                        }
                    }
                }
                self.folders = std::mem::take(items);
                // Keep the previous values until set_environment has compared
                // each replacement with any read in progress.
                let mut present = HashSet::new();
                for env in b["environments"].as_array_mut().into_iter().flatten() {
                    present.insert(s(&env["environmentId"]).to_owned());
                    self.set_environment(env.take());
                }
                self.environments.retain(|id, _| present.contains(id));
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
                self.before_follow.remove(id);
                self.verify.remove(id);
                self.versions.remove(id);
                if self.folders.iter().any(|f| f["defaultEnvironmentId"] == id) {
                    self.missing.insert(id.to_owned(), Missing::Removed);
                } else {
                    self.missing.remove(id);
                }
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
            "remove" => {
                if let Some(removed) = &mut self.removed_during_init {
                    removed.insert(s(&v["workspaceId"]).to_owned());
                }
                self.folders.retain(|f| {
                    if f["workspaceId"] != v["workspaceId"] {
                        return true;
                    }
                    let id = s(&f["defaultEnvironmentId"]);
                    if self.missing.get(id) == Some(&Missing::Removed) {
                        self.missing.remove(id);
                    }
                    false
                });
            }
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
        // If the selected workspace disappears, the draft still belongs to
        // it. Never silently send the draft to the next workspace in order.
        if can_select && self.selected.is_empty() {
            self.selected = self
                .folders
                .first()
                .map(|f| s(&f["workspaceId"]).to_string())
                .unwrap_or_default();
        }
        archive_changed
    }
    pub fn unavailable(&self, folder: &Value) -> bool {
        self.missing
            .contains_key(s(&folder["defaultEnvironmentId"]))
    }
    fn available(&self, id: &str) -> Option<&Value> {
        self.folders
            .iter()
            .find(|f| f["workspaceId"] == id && !self.unavailable(f))
    }
    pub fn selection_version(&self) -> u64 {
        self.selection_version
    }

    pub fn mark_choice(&mut self) {
        self.selection_version = self.selection_version.wrapping_add(1);
    }

    pub fn select(&mut self, id: &str) -> bool {
        if self.available(id).is_none() {
            return false;
        }
        self.mark_choice();
        // A picker response can precede even the first baseline and RPC.
        self.user_selected = true;
        id.clone_into(&mut self.selected);
        true
    }

    // A workspace/create receipt may only switch the target if no newer
    // choice happened since the request was issued.
    pub fn select_created(&mut self, id: &str, issued_at: u64) -> bool {
        if self.selection_version != issued_at || self.available(id).is_none() {
            return false;
        }
        self.user_selected = true;
        id.clone_into(&mut self.selected);
        true
    }
    pub fn begin_default(&mut self) {
        self.removed_during_init = Some(HashSet::new());
    }
    pub fn finish_default(&mut self, folder: &Value, can_select: bool) {
        let Some(removed) = self.removed_during_init.take() else {
            return;
        };
        let Some(id) = folder["workspaceId"].as_str() else {
            return;
        };
        if removed.contains(id)
            || self.unavailable(folder)
            || (!self.selected.is_empty() && self.current().is_none())
        {
            return;
        }
        // A newly created default may beat follow. Never replace a newer
        // stream projection (title, environment, session membership).
        if !self.folders.iter().any(|f| f["workspaceId"] == id) {
            self.apply_with_selection(json!({"type":"upsert","workspace":folder}), false);
        }
        if can_select && !self.user_selected && self.available(id).is_some() {
            id.clone_into(&mut self.selected);
            self.collapsed.remove(id);
        }
    }
    pub fn current(&self) -> Option<&Value> {
        self.available(&self.selected)
    }
    pub fn session_workspace(&self) -> Result<Option<&str>, &'static str> {
        if self.selected.is_empty() {
            return Ok(None);
        }
        let folder = self.current().ok_or(RESELECT)?;
        if self.main_directory_unconfirmed(folder) {
            return Err(UNCONFIRMED);
        }
        Ok(Some(self.selected.as_str()))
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

    fn other(paths: &[&str]) -> Value {
        let mut env = environment(paths, 1);
        env["environmentId"] = json!("other");
        env
    }

    fn both(first: &Value, second: &Value) -> Value {
        json!({
            "items":[{"workspaceId":"w","defaultEnvironmentId":"e"},
                     {"workspaceId":"y","defaultEnvironmentId":"other"}],
            "environments":[first, second]
        })
    }

    fn pending_check() -> (Registry, u64, Value) {
        let mut reg = Registry::default();
        let state = both(&environment(&["A", "B"], 1), &other(&["D", "E", "F"]));
        reg.apply(json!({"type":"baseline","value":state}));
        let edit = reg.edit("w").unwrap();
        reg.prepare_save(&edit).unwrap().into_request().unwrap();
        reg.unknown_save();
        let check = reg.start_check().unwrap();
        (reg, check, state)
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
            let other = other(&["D", "E"]);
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
            let check = reg.start_check().unwrap();
            reg.finish_check(check, Ok(both(&saved, &other))).unwrap();
            assert!(reg.verify.is_empty());
            let request = reg.prepare_save(&y).unwrap().into_request().unwrap();
            assert_eq!(request["request"]["environmentId"], "other");
            assert_eq!(
                request["request"]["resources"],
                environment(&["E", "D"], 0)["resources"]
            );
        }
    }

    #[test]
    fn complete_snapshot_invalidates_only_changed_drafts_and_queued_writes() {
        for changed in [false, true] {
            let (mut reg, check, mut state) = pending_check();
            let mut edit = reg.edit("y").unwrap();
            edit.paths.swap(0, 1);
            let queued = reg.prepare_save(&edit).unwrap();
            if changed {
                state["environments"][1] = other(&["D", "E"]);
            }
            reg.finish_check(check, Ok(state)).unwrap();
            assert_eq!(edit.request(&reg).is_err(), changed);
            assert_eq!(queued.into_request().is_err(), changed);
            reg.cancel_save();
            let mut reopened = reg.edit("y").unwrap();
            reopened.paths.swap(0, 1);
            let request = reg.prepare_save(&reopened).unwrap().into_request().unwrap();
            let expected = if changed {
                other(&["E", "D"])
            } else {
                other(&["E", "D", "F"])
            };
            assert_eq!(request["request"]["resources"], expected["resources"]);
        }
    }

    #[test]
    fn stale_snapshot_cannot_roll_back_follow_replace_or_receipt() {
        for event in ["follow", "replace", "receipt", "lost"] {
            let (mut reg, check, state) = pending_check();
            let fresh = other(&["D", "E"]);
            let later = both(&state["environments"][0], &fresh);
            match event {
                "follow" => {
                    reg.apply(json!({"type":"environment","environment":fresh}));
                }
                "replace" => {
                    reg.apply(json!({"type":"replace","value":later}));
                }
                _ => {
                    let mut edit = reg.edit("y").unwrap();
                    edit.paths.pop();
                    reg.prepare_save(&edit).unwrap().into_request().unwrap();
                    if event == "lost" {
                        reg.unknown_save();
                    } else {
                        reg.finish_save(&fresh);
                    }
                }
            }
            reg.finish_check(check, Ok(state)).unwrap();
            if event == "lost" {
                assert!(reg.edit("y").is_none());
                assert!(reg.edit("w").is_some());
            } else {
                assert_eq!(reg.edit("y").unwrap().paths, ["D", "E"]);
            }
            if let Some(retry) = reg.start_check() {
                reg.finish_check(retry, Ok(later)).unwrap();
            }
            assert_eq!(reg.edit("y").unwrap().paths, ["D", "E"]);
            assert!(reg.verify.is_empty());
        }
    }

    #[test]
    fn ambiguous_snapshot_revokes_concurrent_draft_until_another_read() {
        let (mut reg, check, mut state) = pending_check();
        reg.apply(json!({"type":"environment","environment":other(&["D", "E"])}));
        let draft = reg.edit("y").unwrap();
        let queued = reg.prepare_save(&draft).unwrap();
        state["environments"][1] = other(&["E"]);
        reg.finish_check(check, Ok(state.clone())).unwrap();
        assert!(queued.into_request().is_err());
        reg.cancel_save();
        assert!(reg.edit("y").is_none());
        assert!(reg.edit("w").is_some());
        let retry = reg.start_check().unwrap();
        reg.finish_check(retry, Ok(state)).unwrap();
        assert_eq!(reg.edit("y").unwrap().paths, ["E"]);
        assert!(draft.request(&reg).is_err());
    }

    #[test]
    fn environment_introduced_during_a_read_must_not_trust_a_conflicting_snapshot() {
        let (mut reg, check, mut state) = pending_check();
        let mut extra = environment(&["G", "H"], 1);
        extra["environmentId"] = json!("extra");
        reg.apply(json!({"type":"environment","environment":extra}));
        let folder = json!({"workspaceId":"new","defaultEnvironmentId":"extra"});
        reg.apply(json!({"type":"upsert","workspace":folder}));
        let draft = reg.edit("new").unwrap();
        extra["resources"] = environment(&["G"], 1)["resources"].take();
        state["items"].as_array_mut().unwrap().push(folder);
        state["environments"].as_array_mut().unwrap().push(extra);
        reg.finish_check(check, Ok(state.clone())).unwrap();
        assert!(reg.edit("new").is_none());
        assert!(reg.edit("w").is_some() && reg.edit("y").is_some());
        let retry = reg.start_check().unwrap();
        reg.finish_check(retry, Ok(state)).unwrap();
        assert!(reg.prepare_save(&draft).is_err());
        assert_eq!(reg.edit("new").unwrap().paths, ["G"]);
    }

    #[test]
    fn picker_selection_before_the_first_baseline_survives_startup() {
        let mut reg = Registry::default();
        let state = both(&environment(&["A"], 1), &other(&["D"]));
        // workspace/create completed before the first follow baseline.
        reg.apply(json!({"type":"upsert","workspace":state["items"][1]}));
        assert!(reg.select("y"));
        reg.apply(json!({"type":"baseline","value":state}));
        reg.begin_default();
        reg.finish_default(&state["items"][0], true);
        assert_eq!(reg.session_workspace(), Ok(Some("y")));
    }

    #[test]
    fn an_attachment_or_pending_send_alone_protects_the_destination() {
        let state = both(&environment(&["A"], 1), &other(&["D"]));
        assert!(can_auto_select("", None, 0, false));
        for pending in [Some(""), None] {
            let mut reg = Registry::default();
            reg.apply(json!({"type":"baseline","value":state}));
            reg.begin_default();
            reg.finish_default(
                &state["items"][1],
                can_auto_select("", pending, 0, pending.is_none()),
            );
            assert_eq!(reg.session_workspace(), Ok(Some("w")));
        }
    }

    #[test]
    fn unassigned_draft_waits_for_a_choice_in_either_arrival_order() {
        let state = snapshot(&environment(&["A"], 1));
        let can_select = can_auto_select("", None, 0, true);
        for reply_first in [false, true] {
            let mut reg = Registry::default();
            reg.apply(json!({"type":"baseline","value":{"items":[]}}));
            reg.begin_default();
            let folder = &state["items"][0];
            for reply in [reply_first, !reply_first] {
                if reply {
                    reg.finish_default(folder, can_select);
                } else {
                    reg.apply_with_selection(json!({"type":"replace","value":state}), can_select);
                }
                assert_eq!(reg.folders.len(), 1);
                assert_eq!(reg.session_workspace(), Ok(None));
            }
            assert!(reg.select("w"));
            assert_eq!(reg.session_workspace(), Ok(Some("w")));
        }
    }

    #[test]
    fn a_default_created_and_deleted_in_a_gap_cannot_be_reinserted() {
        let (mut reg, edit) = setup();
        reg.begin_default();
        reg.offline();
        reg.apply(json!({"type":"baseline","value":snapshot(&edit.base.original)}));
        reg.finish_default(
            &json!({"workspaceId":"y","defaultEnvironmentId":"other"}),
            true,
        );
        assert_eq!(reg.folders.len(), 1);
        assert_eq!(reg.session_workspace(), Ok(Some("w")));
    }

    #[test]
    fn default_receipt_cannot_replace_membership_or_cross_a_subscription_gap() {
        for event in ["replace", "reconnect", "rename", "reselect"] {
            let mut reg = Registry::default();
            let x = environment(&["A"], 1);
            let state = both(&x, &other(&["D"]));
            let y = &state["items"][1];
            reg.apply(json!({"type":"baseline","value":state}));
            reg.begin_default();
            match event {
                "replace" => {
                    reg.apply(json!({"type":"replace","value":snapshot(&x)}));
                }
                "reconnect" => {
                    reg.offline();
                    reg.apply(json!({"type":"baseline","value":snapshot(&x)}));
                }
                "rename" => {
                    let mut updated = y.clone();
                    updated["title"] = json!("New title");
                    updated["sessionIds"] = json!(["s"]);
                    reg.apply(json!({"type":"upsert","workspace":updated}));
                }
                _ => assert!(reg.select("w")), // Explicitly choose the current row.
            }
            reg.finish_default(y, true);
            if event == "rename" {
                assert_eq!(reg.session_workspace(), Ok(Some("y")));
                assert_eq!(reg.for_session("s").unwrap()["title"], "New title");
            } else {
                assert_eq!(reg.session_workspace(), Ok(Some("w")));
                assert_eq!(reg.available("y").is_some(), event == "reselect");
            }
        }
    }

    #[test]
    fn deletion_before_the_first_follow_frame_blocks_a_late_creation() {
        let (mut reg, edit) = setup();
        let x = &edit.base.original;
        let fresh = both(x, &other(&["D", "E"]));
        for state in [fresh.clone(), snapshot(x)] {
            let draft = reg.edit("w").unwrap();
            reg.prepare_save(&draft).unwrap().into_request().unwrap();
            reg.unknown_save();
            let check = reg.start_check().unwrap();
            reg.finish_check(check, Ok(state)).unwrap();
        }
        reg.apply(json!({"type":"environment","environment":fresh["environments"][1]}));
        reg.apply(json!({"type":"upsert","workspace":fresh["items"][1]}));
        assert!(!reg.select("y"));
        assert!(reg.edit("y").is_none());
    }

    #[test]
    fn snapshot_can_introduce_directories_before_the_first_follow_frame() {
        for first in ["matching", "old", "replace"] {
            let (mut reg, edit) = setup();
            reg.prepare_save(&edit).unwrap().into_request().unwrap();
            reg.unknown_save();
            let check = reg.start_check().unwrap();
            let x = &edit.base.original;
            let fresh = both(x, &other(&["D", "E"]));
            reg.finish_check(check, Ok(fresh.clone())).unwrap();
            assert_eq!(reg.folders.len(), 1);
            assert!(!reg.select("y"));
            assert!(reg.start_check().is_none());
            let old = other(&["D", "E", "F"]);
            if first == "replace" {
                reg.apply(json!({"type":"replace","value":snapshot(x)}));
                reg.apply(json!({"type":"replace","value":both(x, &old)}));
            } else {
                let initial = if first == "matching" {
                    &fresh["environments"][1]
                } else {
                    &other(&["D"])
                };
                reg.apply(json!({"type":"environment","environment":initial}));
                reg.apply(json!({"type":"upsert","workspace":fresh["items"][1]}));
                if first == "old" {
                    reg.apply(json!({"type":"environment","environment":old}));
                }
            }
            assert!(reg.select("y"));
            if first != "matching" {
                assert!(reg.edit("y").is_none());
                assert!(reg.edit("w").is_some());
                let retry = reg.start_check().unwrap();
                reg.finish_check(retry, Ok(fresh)).unwrap();
            }
            assert!(reg.start_check().is_none());
            let mut draft = reg.edit("y").unwrap();
            draft.paths.swap(0, 1);
            let sent = reg.prepare_save(&draft).unwrap().into_request().unwrap();
            assert_eq!(
                sent["request"]["resources"],
                other(&["E", "D"])["resources"]
            );
        }
    }

    #[test]
    fn missing_during_a_concurrent_update_blocks_new_sessions_until_confirmed() {
        for deleted in [true, false] {
            let (mut reg, check, state) = pending_check();
            assert!(reg.select("y"));
            let changed = other(&["D", "E"]);
            reg.apply(json!({"type":"environment","environment":changed}));
            let x = &state["environments"][0];
            reg.finish_check(check, Ok(snapshot(x))).unwrap();
            let retry = reg.start_check().unwrap();
            assert_eq!(reg.session_workspace(), Err(RESELECT));
            assert!(!reg.select("y"));
            assert!(reg.edit("w").is_some());
            // A delayed environment update supersedes the read, but does
            // not prove that Y still exists. Even a positive reply is stale.
            reg.apply(json!({"type":"environment","environment":state["environments"][1]}));
            assert!(!reg.select("y"));
            assert_eq!(reg.session_workspace(), Err(RESELECT));
            reg.finish_check(retry, Ok(state.clone())).unwrap();
            assert_eq!(reg.session_workspace(), Err(RESELECT));
            let retry = reg.start_check().unwrap();
            let latest = if deleted {
                snapshot(x)
            } else {
                both(x, &changed)
            };
            reg.finish_check(retry, Ok(latest)).unwrap();
            if deleted {
                assert_eq!(reg.session_workspace(), Err(RESELECT));
            } else {
                assert_eq!(reg.session_workspace(), Ok(Some("y")));
                assert!(reg.edit("y").is_some());
            }
        }
    }

    #[test]
    fn missing_workspace_cannot_redirect_a_draft_to_the_remaining_workspace() {
        let (mut reg, check, state) = pending_check();
        assert!(reg.select("y"));
        let queued = reg.prepare_save(&reg.edit("y").unwrap()).unwrap();
        // Even if the original reason for the read is now stale, the
        // snapshot's deletion of Y still matters.
        reg.apply(json!({"type":"environment","environment":environment(&["A"], 2)}));
        reg.finish_check(check, Ok(snapshot(&state["environments"][0])))
            .unwrap();
        assert!(queued.into_request().is_err());
        reg.cancel_save();
        for frame in [
            json!({"type":"environment","environment":state["environments"][1]}),
            json!({"type":"environmentRemoved","environmentId":"other"}),
            json!({"type":"remove","workspaceId":"y"}),
        ] {
            reg.apply(frame);
            assert!(!reg.select("y"));
            assert_eq!(reg.session_workspace(), Err(RESELECT));
        }
        assert!(reg.select("w"));
        assert_eq!(reg.session_workspace(), Ok(Some("w")));
    }

    #[test]
    fn failed_read_cannot_strand_a_later_save_in_another_environment() {
        let (mut reg, edit) = setup();
        let other = other(&["D", "E"]);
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
        let fresh = both(&edit.base.original, &other);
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

    fn provisional_member() -> Registry {
        let (mut reg, edit) = setup();
        reg.prepare_save(&edit).unwrap().into_request().unwrap();
        let first = environment(&["B", "A", "C"], 2);
        reg.finish_save(&first);
        let second = reg.edit("w").unwrap();
        reg.prepare_save(&second).unwrap().into_request().unwrap();
        let saved = environment(&["B", "A"], 3);
        reg.finish_save(&saved);
        reg.apply(
            json!({"type":"upsert","workspace":{"workspaceId":"y","defaultEnvironmentId":"other","path":"D"}}),
        );
        // An older frame for X starts a check while the snapshot already knows Y.
        reg.apply(json!({"type":"environment","environment":environment(&["B", "A", "C"], 2)}));
        let check = reg.start_check().unwrap();
        reg.finish_check(check, Ok(both(&saved, &other(&["E"]))))
            .unwrap();
        reg
    }

    #[test]
    fn verified_snapshot_path_replaces_creation_receipt_before_first_follow() {
        let mut reg = provisional_member();
        assert_eq!(reg.folders.len(), 2);
        let y = &reg.folders[1];
        assert_eq!(y["workspaceId"], "y");
        assert_eq!(reg.directories(y), ["E"]);
        assert_eq!(
            reg.directories(
                &json!({"workspaceId":"ghost","defaultEnvironmentId":"other","path":"D"})
            ),
            ["D"]
        );
        assert!(reg.syncing(y));
        assert!(reg.edit("y").is_none());
        assert!(reg.edit("w").is_some());
        assert!(reg.select("y"));
        assert_eq!(reg.session_workspace(), Err(UNCONFIRMED));
        reg.apply(json!({"type":"environment","environment":other(&["E"])}));
        assert_eq!(reg.directories(&reg.folders[1]), ["E"]);
        assert!(!reg.syncing(&reg.folders[1]));
        assert_eq!(reg.session_workspace(), Ok(Some("y")));
        assert!(reg.edit("y").is_some());
    }

    #[test]
    fn refresh_retries_a_provisional_environment_without_a_follow_frame() {
        let mut reg = provisional_member();
        assert!(reg.select("y"));
        assert_eq!(reg.session_workspace(), Err(UNCONFIRMED));
        assert!(reg.start_check().is_none());
        reg.refresh_check();
        let check = reg.start_check().unwrap();
        reg.finish_check(
            check,
            Ok(both(&environment(&["B", "A"], 3), &other(&["E"]))),
        )
        .unwrap();
        assert!(!reg.syncing(&reg.folders[1]));
        assert_eq!(reg.directories(&reg.folders[1]), ["E"]);
        assert_eq!(reg.session_workspace(), Ok(Some("y")));
        assert!(reg.edit("y").is_some());
        // The first stream frame later must not reopen the block.
        reg.apply(json!({"type":"environment","environment":other(&["E"])}));
        assert_eq!(reg.session_workspace(), Ok(Some("y")));
    }

    #[test]
    fn stream_update_after_snapshot_precedes_first_frame_keeps_stream_display() {
        let mut reg = Registry::default();
        reg.apply(json!({"type":"baseline","value":{
            "items":[{"workspaceId":"w","defaultEnvironmentId":"e"}],
            "environments":[environment(&["A","B","C"],1)]
        }}));
        let edit = reg.edit("w").unwrap();
        reg.prepare_save(&edit).unwrap().into_request().unwrap();
        reg.unknown_save();
        let check = reg.start_check().unwrap();
        reg.apply(json!({"type":"environment","environment":environment(&["A"],2)}));
        reg.finish_check(check, Ok(snapshot(&environment(&["A", "B"], 3))))
            .unwrap();
        assert!(reg.verify.contains("e"));
        assert!(reg.start_check().is_some());
        reg.apply(json!({"type":"environment","environment":environment(&["A","D"],4)}));
        assert_eq!(reg.directories(&reg.folders[0]), ["A", "D"]);
    }

    #[test]
    fn refreshed_provisional_environment_saves_without_stream_receipt() {
        let mut reg = provisional_member();
        assert!(reg.select("y"));
        reg.refresh_check();
        let check = reg.start_check().unwrap();
        reg.finish_check(
            check,
            Ok(both(&environment(&["B", "A"], 3), &other(&["E"]))),
        )
        .unwrap();
        let mut edit = reg.edit("y").unwrap();
        assert_eq!(edit.paths, ["E"]);
        edit.paths.push("D".into());
        reg.prepare_save(&edit).unwrap().into_request().unwrap();
        reg.finish_save(&other(&["E", "D"]));
        assert_eq!(reg.edit("y").unwrap().paths, ["E", "D"]);
    }

    #[test]
    fn lost_save_after_refresh_blocks_until_confirmed() {
        let mut reg = provisional_member();
        assert!(reg.select("y"));
        reg.refresh_check();
        let check = reg.start_check().unwrap();
        reg.finish_check(
            check,
            Ok(both(&environment(&["B", "A"], 3), &other(&["E"]))),
        )
        .unwrap();
        let edit = reg.edit("y").unwrap();
        reg.prepare_save(&edit).unwrap().into_request().unwrap();
        reg.unknown_save();
        assert!(reg.edit("y").is_none());
        let retry = reg.start_check().unwrap();
        reg.finish_check(
            retry,
            Ok(both(&environment(&["B", "A"], 3), &other(&["E", "D"]))),
        )
        .unwrap();
        assert_eq!(reg.edit("y").unwrap().paths, ["E", "D"]);
    }

    #[test]
    fn delayed_stream_frame_during_refresh_keeps_snapshot_display() {
        let mut reg = provisional_member();
        assert!(reg.select("y"));
        reg.refresh_check();
        let check = reg.start_check().unwrap();
        reg.apply(json!({"type":"environment","environment":other(&["E", "F"])}));
        assert_eq!(reg.directories(&reg.folders[1]), ["E"]);
        reg.finish_check(
            check,
            Ok(both(&environment(&["B", "A"], 3), &other(&["E"]))),
        )
        .unwrap();
        assert_eq!(reg.directories(&reg.folders[1]), ["E"]);
        let retry = reg.start_check().unwrap();
        reg.finish_check(
            retry,
            Ok(both(&environment(&["B", "A"], 3), &other(&["E"]))),
        )
        .unwrap();
        assert_eq!(reg.directories(&reg.folders[1]), ["E"]);
        assert_eq!(reg.session_workspace(), Ok(Some("y")));
        assert!(reg.edit("y").is_some());
    }

    #[test]
    fn conflicting_first_follow_frame_keeps_send_blocked_until_sync() {
        let mut reg = provisional_member();
        assert!(reg.select("y"));
        reg.apply(json!({"type":"environment","environment":other(&["D"])}));
        assert_eq!(reg.directories(&reg.folders[1]), ["E"]);
        assert!(reg.syncing(&reg.folders[1]));
        assert!(reg.edit("y").is_none());
        assert_eq!(reg.session_workspace(), Err(UNCONFIRMED));
        let saved = environment(&["B", "A"], 3);
        let check = reg.start_check().unwrap();
        reg.finish_check(check, Ok(both(&saved, &other(&["E"]))))
            .unwrap();
        assert!(reg.verify.is_empty());
        assert_eq!(reg.directories(&reg.folders[1]), ["E"]);
        assert!(!reg.syncing(&reg.folders[1]));
        assert_eq!(reg.session_workspace(), Ok(Some("y")));
        assert!(reg.edit("y").is_some());
    }

    #[test]
    fn snapshot_main_directory_change_during_concurrent_follow_blocks_sending() {
        for confirmed in [["D"], ["E"]] {
            let (mut reg, edit) = setup();
            reg.prepare_save(&edit).unwrap().into_request().unwrap();
            reg.unknown_save();
            let check = reg.start_check().unwrap();
            let x = &edit.base.original;
            reg.apply(json!({"type":"environment","environment":other(&["D"])}));
            reg.apply(
                json!({"type":"upsert","workspace":{"workspaceId":"y","defaultEnvironmentId":"other","path":"D"}}),
            );
            assert!(reg.select("y"));
            reg.finish_check(check, Ok(both(x, &other(&["E"]))))
                .unwrap();
            assert_eq!(reg.directories(&reg.folders[1]), ["E"]);
            assert!(reg.syncing(&reg.folders[1]));
            assert!(reg.edit("y").is_none());
            assert_eq!(reg.session_workspace(), Err(UNCONFIRMED));
            let retry = reg.start_check().unwrap();
            reg.finish_check(retry, Ok(both(x, &other(&confirmed))))
                .unwrap();
            if confirmed == ["D"] {
                assert_eq!(reg.directories(&reg.folders[1]), ["D"]);
                assert_eq!(reg.session_workspace(), Ok(Some("y")));
                assert!(reg.edit("y").is_some());
            } else {
                assert_eq!(reg.directories(&reg.folders[1]), ["E"]);
                assert_eq!(reg.session_workspace(), Ok(Some("y")));
                assert!(reg.edit("y").is_some());
                reg.apply(json!({"type":"environment","environment":other(&["E"])}));
                assert_eq!(reg.directories(&reg.folders[1]), ["E"]);
                assert_eq!(reg.session_workspace(), Ok(Some("y")));
            }
        }
    }

    #[test]
    fn late_create_receipt_cannot_override_a_newer_choice() {
        let mut reg = Registry::default();
        reg.apply(json!({"type":"baseline","value":both(&environment(&["A"],1), &other(&["D"]))}));
        let token = reg.selection_version();
        assert!(reg.select("w"));
        assert!(!reg.select_created("y", token));
        assert_eq!(reg.session_workspace(), Ok(Some("w")));
    }

    #[test]
    fn create_receipt_before_any_choice_selects_the_new_workspace() {
        let mut reg = Registry::default();
        reg.apply(json!({"type":"baseline","value":both(&environment(&["A"],1), &other(&["D"]))}));
        let token = reg.selection_version();
        assert!(reg.select_created("y", token));
        assert_eq!(reg.session_workspace(), Ok(Some("y")));
    }

    #[test]
    fn concurrent_create_receipts_before_a_choice_keep_both_eligible() {
        let mut reg = Registry::default();
        reg.apply(json!({"type":"baseline","value":both(&environment(&["A"],1), &other(&["D"]))}));
        reg.apply(
            json!({"type":"upsert","workspace":{"workspaceId":"z","defaultEnvironmentId":"other"}}),
        );
        let token = reg.selection_version();
        assert!(reg.select_created("y", token));
        assert!(reg.select_created("z", token));
        assert_eq!(reg.session_workspace(), Ok(Some("z")));
    }

    #[test]
    fn choice_between_create_requests_invalidates_only_the_earlier_token() {
        let mut reg = Registry::default();
        reg.apply(json!({"type":"baseline","value":both(&environment(&["A"],1), &other(&["D"]))}));
        reg.apply(
            json!({"type":"upsert","workspace":{"workspaceId":"z","defaultEnvironmentId":"other"}}),
        );
        let token0 = reg.selection_version();
        assert!(reg.select("w"));
        let token1 = reg.selection_version();
        assert_ne!(token1, token0);
        assert!(!reg.select_created("z", token0));
        assert!(reg.select_created("z", token1));
        assert_eq!(reg.session_workspace(), Ok(Some("z")));
    }

    #[test]
    fn created_workspace_keeps_a_late_default_from_switching() {
        let mut reg = Registry::default();
        reg.apply(json!({"type":"baseline","value":{"items":[],"environments":[]}}));
        reg.begin_default();
        let token = reg.selection_version();
        let created = json!({"workspaceId":"y","defaultEnvironmentId":"other"});
        reg.apply(json!({"type":"upsert","workspace":created}));
        assert!(reg.select_created("y", token));
        reg.finish_default(&json!({"workspaceId":"w","defaultEnvironmentId":"e"}), true);
        assert_eq!(reg.folders.len(), 2);
        assert_eq!(reg.session_workspace(), Ok(Some("y")));
    }

    #[test]
    fn session_choice_invalidates_pending_create_receipts() {
        let mut reg = Registry::default();
        reg.apply(json!({"type":"baseline","value":both(&environment(&["A"],1), &other(&["D"]))}));
        let token = reg.selection_version();
        reg.mark_choice();
        assert!(!reg.select_created("y", token));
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
