#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod delivery;
mod harness;
mod perf;
mod scroll;
mod search;
mod timeline;
mod view;
mod workspace;

use gpui::{prelude::*, *};
use gpui_component::{
    Root, Theme, ThemeMode,
    input::{InputEvent, InputState, TextareaState},
};
use harness::{Host, Job, Update};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::mpsc,
    time::Duration,
};
use timeline::{Timeline, s};

#[derive(Clone, Copy, PartialEq)]
enum Panel {
    Detail,
    Chat,
    Models,
    Plugins,
    Settings,
    Tasks,
    Modes,
    Permissions,
    Workspaces,
    More,
    Trace,
}

#[derive(Clone)]
struct Change {
    key: String,
    enable: bool,
    revision: Option<u64>,
}
impl Change {
    fn rpc(&self) -> (&'static str, Value) {
        if let Some(revision) = self.revision {
            (
                "settings/update",
                json!({"ns":self.key,"patch":{"enabled":self.enable},"expectedRevision":revision}),
            )
        } else {
            (
                "pluginManager/setPluginEnabled",
                json!({"id":self.key,"enabled":self.enable}),
            )
        }
    }
}

struct Desktop {
    detail: Option<timeline::Detail>,
    detail_list: ListState,
    confirm: Option<Change>,
    jobs: Option<mpsc::Sender<Job>>,
    url: String,
    error: String,
    epoch: u64,
    session: String,
    sessions: Vec<Value>,
    selected_row: Option<usize>,
    filtered: Vec<workspace::Entry>,
    registry: workspace::Registry,
    initialize_default: bool,
    directory_edit: Option<workspace::DirectoryEdit>,
    directory_check_error: String,
    searching: bool,
    inspector: bool,
    api_key: Entity<InputState>,
    key_configured: Option<bool>,
    new_model: Option<(String, String)>,
    permission: String,
    default_permission: String,
    permissions: Vec<Value>,
    mode: String,
    modes: Vec<Value>,
    tasks: Vec<Value>,
    model: String,
    default_model: String,
    models: Vec<(String, String)>,
    plugins: Vec<Value>,
    settings: Vec<Value>,
    panel: Panel,
    list: ListState,
    wheel: scroll::Wheel,
    visible_text: view::VisibleText,
    dirty_tail: Option<usize>,
    timeline: Timeline,
    search: Entity<InputState>,
    results: search::Search,
    title_input: Entity<InputState>,
    renaming: bool,
    composer: Entity<TextareaState>,
    drafts: HashMap<String, String>,
    attachments: HashMap<String, std::path::PathBuf>,
    pending: Option<String>,
    creates: VecDeque<u64>,
    loaded: bool,
    loading_page: bool,
    running: bool,
    queue: usize,
    resuming: bool,
    client: String,
    reconnect: bool,
    approvals: delivery::Approvals,
    host: Host,
    generation: u64,
    last_restart: Option<std::time::Instant>,
    option_pending: Option<&'static str>,
    failed_options: std::collections::HashSet<&'static str>,
    outbox: delivery::Outbox,
    sidebar: bool,
    bench: Option<perf::Bench>,
    demo: bool,
}
fn route(v: &Value) -> String {
    if v["model"].is_string() {
        format!("{}/{}", s(&v["provider"]), s(&v["model"]))
    } else {
        String::new()
    }
}

impl Desktop {
    fn new(host: Host, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let composer = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("描述你想要构建的内容")
                .auto_grow(1, 7)
                .submit_on_enter(true)
        });
        let search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("搜索会话、正文或目录")
                .clean_on_escape()
        });
        let title_input = cx.new(|cx| InputState::new(window, cx).placeholder("会话标题"));
        cx.subscribe(&title_input, |this, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::PressEnter { .. }) {
                this.rename(cx)
            }
        })
        .detach();
        cx.subscribe_in(&composer, window, |this, _, e: &InputEvent, w, cx| {
            if matches!(e, InputEvent::Change) {
                cx.notify();
            }
            if let InputEvent::PressEnter { shift: false, .. } = e {
                this.send(w, cx)
            }
        })
        .detach();
        cx.subscribe(&search, |this, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                this.search_sessions(false, cx);
                cx.notify()
            }
        })
        .detach();
        let mut app = Self {
            detail: None,
            detail_list: ListState::new(0, ListAlignment::Top, px(100.)),
            jobs: None,
            confirm: None,
            url: String::new(),
            error: String::new(),
            epoch: 0,
            session: String::new(),
            sessions: vec![],
            selected_row: None,
            filtered: vec![],
            registry: Default::default(),
            initialize_default: true,
            directory_edit: None,
            directory_check_error: String::new(),
            searching: false,
            inspector: false,
            key_configured: None,
            api_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("DeepSeek API Key")
                    .masked(true)
            }),
            new_model: None,
            permission: String::new(),
            default_permission: String::new(),
            permissions: vec![],
            mode: String::new(),
            modes: vec![],
            tasks: vec![],
            model: String::new(),
            default_model: String::new(),
            models: vec![],
            plugins: vec![],
            settings: vec![],
            panel: Panel::Chat,
            dirty_tail: None,
            wheel: Default::default(),
            visible_text: Default::default(),
            list: ListState::new(0, ListAlignment::Top, px(220.)),
            timeline: Timeline::default(),
            search,
            results: Default::default(),
            title_input,
            renaming: false,
            composer,
            drafts: HashMap::new(),
            attachments: HashMap::new(),
            pending: None,
            creates: VecDeque::new(),
            loaded: false,
            loading_page: false,
            running: false,
            queue: 0,
            resuming: false,
            client: String::new(),
            reconnect: false,
            approvals: Default::default(),
            host,
            generation: 0,
            last_restart: None,
            option_pending: None,
            failed_options: Default::default(),
            outbox: Default::default(),
            sidebar: true,
            bench: None,
            demo: false,
        };
        if perf::setup(&mut app, window, cx) {
            return app;
        }
        app.connect(window, cx);
        cx.spawn(async move |view, cx| {
            loop {
                async_io::Timer::after(Duration::from_secs(20)).await;
                if view
                    .update(cx, |this, _| {
                        if !this.client.is_empty() {
                            this.refresh()
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        app
    }
    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.reconnect = false;
        self.error.clear();
        let (tx, rx) = async_channel::bounded(256);
        self.jobs = Some(harness::start(self.host.clone(), tx));
        cx.spawn_in(window, async move |view, cx| {
            while let Ok(first) = rx.recv().await {
                // One layout per batch, even with hundreds of token frames queued.
                if !view
                    .update_in(cx, |this, w, cx| {
                        if generation != this.generation || this.jobs.is_none() {
                            return false;
                        }
                        let mut changed = this.apply(first, w, cx);
                        for _ in 0..127 {
                            if this.jobs.is_none() {
                                break;
                            }
                            let Ok(msg) = rx.try_recv() else { break };
                            changed |= this.apply(msg, w, cx);
                        }
                        if changed {
                            this.flush_tail();
                            cx.notify();
                        }
                        this.jobs.is_some()
                    })
                    .unwrap_or(false)
                {
                    break;
                }
                async_io::Timer::after(Duration::from_millis(16)).await;
            }
        })
        .detach();
    }
    fn offline(&mut self, reason: String) {
        self.jobs = None;
        self.creates.clear();
        self.client.clear();
        self.approvals = Default::default();
        self.reconnect = true;
        if !self.results.query.is_empty() {
            self.results.more = false;
            self.results.note = "已断开，显示上次搜索结果";
        }
        self.registry.offline();
        self.registry.cancel_save();
        self.directory_check_error.clear();
        self.directory_edit = None;
        self.loaded = false;
        self.loading_page = false;
        self.running = false;
        self.queue = 0;
        self.resuming = false;
        self.option_pending = None;
        self.error = if self.pending.take().is_some() {
            format!("{reason} · 提交结果未知，已保留草稿，请确认会话记录后重试")
        } else {
            reason
        };
    }
    fn change_option(&mut self, method: &'static str, args: Value) {
        if self.option_pending.is_some()
            || self.pending.is_some()
            || !self.loaded
            || self.client.is_empty()
        {
            self.error = "请等待会话同步或上一次提交完成，再选择设置".into();
            return;
        }
        if self
            .jobs
            .as_ref()
            .is_some_and(|tx| tx.send(Job::Call(method, self.epoch, args)).is_ok())
        {
            self.error.clear();
            self.option_pending = Some(method);
        } else {
            self.offline("无法提交会话设置".into());
        }
    }
    fn blocked(&self) -> bool {
        self.demo
            || self.client.is_empty()
            || self.resuming
            || self.pending.is_some()
            || self.option_pending.is_some()
            || !self.failed_options.is_empty()
            || if self.session.is_empty() {
                !self.registry.ready
            } else {
                !self.loaded
            }
    }
    fn call(&self, method: &'static str, args: Value) {
        if let Some(tx) = &self.jobs {
            let _ = tx.send(Job::Call(method, self.epoch, args));
        }
    }
    fn refresh(&self) {
        self.call("session/list", json!({"_request":{}}))
    }
    fn refresh_workspace(&mut self) {
        self.registry.refresh_check();
        if self.error == harness::DirectorySaveUnknown::MESSAGE {
            self.error.clear();
        }
        self.check_workspace();
    }
    fn check_workspace(&mut self) {
        let check = self.registry.start_check();
        if check.is_some() || !self.registry.needs_check() {
            self.directory_check_error.clear();
        }
        let Some(revision) = check else {
            return;
        };
        if !self
            .jobs
            .as_ref()
            .is_some_and(|tx| tx.send(Job::CheckWorkspace(revision)).is_ok())
        {
            self.offline("无法同步工作区目录".into());
        }
    }
    fn filter(&mut self) {
        self.filtered = self.registry.entries(&self.sessions, &self.results);
    }
    fn refresh_sidebar(&mut self, changed: bool, cx: &App) {
        if changed && !self.results.query.is_empty() {
            self.search_sessions(false, cx);
        } else {
            self.filter();
        }
    }
    fn search_sessions(&mut self, more: bool, cx: &App) {
        if more && !self.results.more {
            return;
        }
        let request = self.results.start(&self.search.read(cx).value(), more);
        self.filter();
        if let Some(tx) = &self.jobs {
            let _ = tx.send(Job::Search(self.results.revision, request));
        } else if !self.results.query.is_empty() {
            self.results.note = "仅搜索标题、目录和 ID";
        }
    }
    fn attach(&self, cx: &mut Context<Self>) {
        if self.pending.is_some() || self.demo {
            return;
        }
        let path = cx.prompt_for_paths(PathPromptOptions {
            directories: false,
            files: true,
            multiple: false,
            prompt: Some("添加附件 · 最多 16 MiB".into()),
        });
        let epoch = self.epoch;
        cx.spawn(async move |view, cx| {
            if let Ok(Ok(Some(paths))) = path.await
                && let Some(file) = paths.into_iter().next()
            {
                let _ = view.update(cx, |this, cx| {
                    if this.epoch == epoch && this.pending.is_none() {
                        this.attachments.insert(this.session.clone(), file);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }
    fn create_workspace(&mut self, path: &std::path::Path) {
        if self.jobs.is_none() {
            return;
        }
        self.creates.push_back(self.registry.selection_version());
        self.call("workspace/create", json!({"request":{"path":path}}));
    }
    fn pick_folder(&self, cx: &mut Context<Self>) {
        let path = cx.prompt_for_paths(PathPromptOptions {
            directories: true,
            files: false,
            multiple: false,
            prompt: Some("选择工作区".into()),
        });
        cx.spawn(async move |view, cx| {
            if let Ok(Ok(Some(paths))) = path.await
                && let Some(first) = paths.first()
            {
                let _ = view.update(cx, |app, _| {
                    app.create_workspace(first);
                });
            }
        })
        .detach();
    }
    fn add_directories(&self, cx: &mut Context<Self>) {
        let Some(edit) = &self.directory_edit else {
            return;
        };
        let token = edit.token;
        let paths = cx.prompt_for_paths(PathPromptOptions {
            directories: true,
            files: false,
            multiple: true,
            prompt: Some("添加工作区目录".into()),
        });
        cx.spawn(async move |view, cx| {
            if let Ok(Ok(Some(paths))) = paths.await {
                let _ = view.update(cx, |this, cx| {
                    if let Some(edit) = &mut this.directory_edit
                        && edit.token == token
                        && !this.registry.saving()
                    {
                        for path in paths {
                            if let Some(path) = path.to_str() {
                                if !edit.paths.iter().any(|p| p == path) {
                                    edit.paths.push(path.into());
                                }
                            } else {
                                edit.error = "Harness 仅支持 UTF-8 目录路径".into();
                            }
                        }
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }
    fn save_directories(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = &mut self.directory_edit else {
            return;
        };
        if self.registry.saving() || !self.registry.ready {
            return;
        }
        match self.registry.prepare_save(edit) {
            Ok(write) => {
                edit.error.clear();
                if !self
                    .jobs
                    .as_ref()
                    .is_some_and(|tx| tx.send(Job::Directories(write)).is_ok())
                {
                    self.offline("无法提交工作区目录".into());
                }
            }
            Err(e) => edit.error = e.to_string(),
        }
        cx.notify();
    }
    fn choose_workspace(&mut self, id: &str) -> bool {
        if !self.registry.select(id) {
            self.error = workspace::RESELECT.into();
            return false;
        }
        if self.error == workspace::RESELECT {
            self.error.clear();
        }
        true
    }
    fn accept_created_workspace(&mut self, id: &str, token: u64) -> bool {
        if !self.registry.select_created(id, token) {
            return false;
        }
        if self.error == workspace::RESELECT {
            self.error.clear();
        }
        true
    }
    fn can_auto_select_workspace(&self, cx: &App) -> bool {
        workspace::can_auto_select(
            &self.session,
            self.pending.as_deref(),
            self.composer.read(cx).text().len(),
            &self.attachments,
        )
    }
    fn current(&self) -> Option<&Value> {
        self.sessions.get(self.selected_row?)
    }
    fn mode_id(&self) -> &str {
        if !self.mode.is_empty() {
            return &self.mode;
        }
        self.current()
            .and_then(|v| v["agentPreset"].as_str())
            .or_else(|| {
                self.modes
                    .iter()
                    .find(|v| v["isDefault"] == true)
                    .and_then(|v| v["id"].as_str())
            })
            .unwrap_or("standard")
    }
    fn panel(&mut self, panel: Panel, cx: &mut Context<Self>) {
        self.directory_edit = None;
        self.renaming = false;
        self.detail = None;
        self.confirm = None;
        self.panel = panel;
        match panel {
            Panel::Workspaces => self.refresh_workspace(),
            Panel::Tasks => self.call("schedule/list", json!({"request":{}})),
            Panel::Modes => self.call("agentPresets/list", json!({})),
            Panel::Permissions => self.call("permissionPresets/catalog", json!({})),
            Panel::Plugins => self.call("pluginManager/listPlugins", json!({})),
            Panel::Settings => self.call("settings/describe", json!({})),
            Panel::Models => {
                self.call("models/catalog", json!({}));
                self.call("credentials/describe", json!({"refs":["DEEPSEEK_API_KEY"]}));
            }
            _ => (),
        }
        cx.notify();
    }
    fn select(&mut self, id: String, w: &mut Window, cx: &mut Context<Self>) {
        let choice = id != self.session;
        self.select_target(id, choice, w, cx);
    }
    fn select_target(&mut self, id: String, choice: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.pending.is_some() || self.option_pending.is_some() {
            return;
        }
        self.directory_edit = None;
        self.renaming = false;
        self.detail = None;
        self.confirm = None;
        self.panel = Panel::Chat;
        if self.demo {
            cx.notify();
            return;
        }
        self.drafts.insert(
            self.session.clone(),
            self.composer.read(cx).value().to_string(),
        );
        if choice {
            self.registry.mark_choice();
        }
        self.session = id;
        self.selected_row = self
            .sessions
            .iter()
            .position(|v| v["sessionId"] == self.session);
        let draft = self.drafts.remove(&self.session).unwrap_or_default();
        self.composer.update(cx, |i, cx| {
            i.set_placeholder(
                if self.session.is_empty() {
                    "描述你想要构建的内容"
                } else {
                    "发消息或创建任务，Shift + Enter 换行"
                },
                w,
                cx,
            );
            i.set_value(draft, w, cx);
        });
        self.epoch += 1;
        self.failed_options.clear();
        self.error.clear();
        self.timeline = Timeline::default();
        self.wheel.clear();
        self.visible_text = Default::default();
        self.list.reset(0);
        self.dirty_tail = None;
        self.loaded = false;
        self.running = false;
        self.queue = 0;
        self.resuming = false;
        self.loading_page = false;
        self.model.clear();
        self.new_model = None;
        self.permission.clear();
        self.mode.clear();
        self.inspector = false;
        if let Some(tx) = &self.jobs {
            let _ = tx.send(Job::Follow(self.epoch, self.session.clone()));
        }
        cx.notify();
    }
    fn rename(&mut self, cx: &mut Context<Self>) {
        if !self.renaming {
            return;
        }
        let name = self.title_input.read(cx).value();
        let title = name.trim();
        if title.is_empty() {
            self.error = "会话标题不能为空".into();
        } else {
            self.error.clear();
            self.call(
                "session/rename",
                json!({"request":{"sessionId":self.session,"title":title}}),
            );
            self.renaming = false;
        }
        cx.notify();
    }
    fn can_resume(&self, cx: &App) -> bool {
        !self.session.is_empty()
            && !self.running
            && self.queue > 0
            && self.composer.read(cx).value().trim().is_empty()
            && !self.attachments.contains_key(&self.session)
    }
    fn resume_queue(&mut self, cx: &mut Context<Self>) {
        if self.blocked() || !self.can_resume(cx) || self.panel != Panel::Chat {
            return;
        }
        self.resuming = true;
        self.error.clear();
        self.call(
            "session/resumeQueue",
            json!({"request":{"sessionId":self.session}}),
        );
        cx.notify();
    }
    fn send(&mut self, _w: &mut Window, cx: &mut Context<Self>) {
        if self.blocked() || self.panel != Panel::Chat {
            return;
        }
        let text = self.composer.read(cx).value().to_string();
        if text.trim().is_empty() && !self.attachments.contains_key(&self.session) {
            return;
        }
        self.error.clear();
        if self.session.is_empty() {
            let workspace = match self.registry.session_workspace() {
                Ok(Some(id)) => id,
                Ok(None) => {
                    if self.registry.folders.is_empty() {
                        self.pick_folder(cx);
                    } else {
                        self.panel(Panel::Workspaces, cx);
                    }
                    return;
                }
                Err(message) => {
                    self.error = message.into();
                    cx.notify();
                    return;
                }
            };
            if self.new_model.is_none() && self.default_model.is_empty() {
                self.panel(Panel::Models, cx);
                return;
            }
            let mut request = json!({"workspaceId":workspace});
            if !self.mode.is_empty() {
                request["agentPreset"] = json!(self.mode);
            }
            if self.jobs.as_ref().is_some_and(|tx| {
                tx.send(Job::Begin(
                    self.epoch,
                    request,
                    self.new_model.clone(),
                    self.permission.clone(),
                ))
                .is_ok()
            }) {
                self.pending = Some(text);
            } else {
                self.offline("无法创建会话".into());
            }
        } else {
            self.prompt(text);
        }
        cx.notify();
    }
    fn prompt(&mut self, text: String) {
        let file = self.attachments.get(&self.session).cloned();
        let request_id = self.outbox.request(&self.session, &text, file.as_deref());
        if !self.jobs.as_ref().is_some_and(|tx| {
            tx.send(Job::Prompt(
                self.epoch,
                self.session.clone(),
                text.clone(),
                file,
                request_id,
            ))
            .is_ok()
        }) {
            self.offline("无法发送，已保留草稿".into());
            return;
        }
        self.pending = Some(text);
        self.wheel.clear();
        self.list.set_follow_mode(FollowMode::Tail);
    }
    fn answer(&mut self, event: &Value, decision: Option<&str>) {
        if decision.is_some() && !self.approvals.start(s(&event["eventId"])) {
            return;
        }
        let outcome = match decision {
            Some(d) => json!({"kind":"result","value":d}),
            None => json!({"kind":"next"}),
        };
        let args = json!({"clientId":self.client,"eventId":event["eventId"],"outcome":outcome});
        if !self.jobs.as_ref().is_some_and(|tx| {
            tx.send(Job::Call("$events/result", self.epoch, args))
                .is_ok()
        }) {
            self.offline("授权连接已断开，请重新连接".into());
        }
    }
    fn apply(&mut self, msg: Update, w: &mut Window, cx: &mut Context<Self>) -> bool {
        match msg {
            Update::Ready(url) => {
                let first = self.url.is_empty();
                self.url = url;
                self.reconnect = false;
                self.error.clear();
                if first
                    && let Ok(id) = std::env::var("DSH_SESSION")
                    && !id.is_empty()
                {
                    self.select(id, w, cx);
                }
                if !first && !self.session.is_empty() {
                    self.select(self.session.clone(), w, cx);
                } else if !first && self.panel != Panel::Chat {
                    self.panel(self.panel, cx);
                }
                self.refresh();
                if self.searching {
                    self.search_sessions(false, cx);
                }
                self.call("models/catalog", json!({}));
                self.call("agentPresets/list", json!({}));
                self.call("permissionPresets/catalog", json!({}));
            }
            Update::WorkspaceOffline => {
                self.registry.offline();
                self.directory_check_error.clear();
            }
            Update::WorkspaceSnapshot(revision, result) => {
                match self.registry.finish_check(revision, result) {
                    Ok(false) => return false,
                    Ok(true) => self.check_workspace(),
                    Err(e) => {
                        self.directory_check_error = format!("工作区目录尚未确认，请刷新重试 · {e}")
                    }
                }
                self.filter();
            }
            Update::WorkspaceBarrier(ready) => {
                let _ = ready.send(());
                return false;
            }
            Update::Search(revision, result) => {
                if !self.results.apply(revision, result) {
                    return false;
                }
                self.filter();
            }
            Update::Workspace(v) => {
                if !self.registry.ready && !matches!(s(&v["type"]), "baseline" | "replace") {
                    return false;
                }
                let archive_changed = self
                    .registry
                    .apply_with_selection(v, self.can_auto_select_workspace(cx));
                // Subscribe before requesting the default. Otherwise a deletion
                // between the RPC and the first baseline has no remove frame.
                if self.registry.ready
                    && std::mem::take(&mut self.initialize_default)
                    && self.session.is_empty()
                {
                    self.registry.begin_default();
                    self.call("workspace/initializeDefault", json!({}));
                }
                self.check_workspace();
                self.refresh_sidebar(archive_changed, cx);
            }
            Update::Answered(client, event, result) => {
                if client != self.client {
                    return false;
                }
                if self.approvals.finish(&event, result.is_ok())
                    && let Err(e) = result
                {
                    self.error = format!("授权提交失败，请重试 · {e}");
                }
            }
            Update::Failed(e) => self.offline(e),
            Update::Disconnected(n, e) if n == 0 || n == self.epoch => {
                if n == 0 {
                    self.offline(format!("连接中断 · {e}"));
                    if std::env::var_os("DSH_WEB_URL").is_none() {
                        let generation = self.generation;
                        cx.spawn_in(w, async move |view, cx| {
                            async_io::Timer::after(Duration::from_secs(1)).await;
                            let _ = view.update_in(cx, |this, w, cx| {
                                if generation == this.generation
                                    && this.reconnect
                                    && this.host.exited()
                                    && this
                                        .last_restart
                                        .is_none_or(|t| t.elapsed() >= Duration::from_secs(30))
                                {
                                    this.last_restart = Some(std::time::Instant::now());
                                    this.connect(w, cx);
                                    cx.notify();
                                }
                            });
                        })
                        .detach();
                    }
                } else {
                    self.loaded = false;
                    self.error = format!("会话订阅中断 · {e}");
                }
            }
            Update::Interaction(v) => match s(&v["type"]) {
                "emit" => match s(&v["event"]) {
                    "api-session/error" if v["args"][0] == self.session => {
                        self.error = s(&v["args"][1]).into()
                    }
                    "api-session/status" => {
                        if let Some(row) = self
                            .sessions
                            .iter_mut()
                            .find(|row| row["sessionId"] == v["args"][0])
                        {
                            row["running"] = v["args"][1].clone()
                        }
                    }
                    event => {
                        for &method in delivery::refresh_for(event) {
                            match method {
                                "session/list" => self.refresh(),
                                "credentials/describe" if self.panel == Panel::Models => {
                                    self.call(method, json!({"refs":["DEEPSEEK_API_KEY"]}))
                                }
                                "schedule/list" if self.panel == Panel::Tasks => {
                                    self.call(method, json!({"request":{}}))
                                }
                                "settings/describe" if self.panel == Panel::Settings => {
                                    self.call(method, json!({}))
                                }
                                "pluginManager/listPlugins" if self.panel == Panel::Plugins => {
                                    self.call(method, json!({}))
                                }
                                "models/catalog" | "permissionPresets/catalog" => {
                                    self.call(method, json!({}))
                                }
                                _ => (),
                            }
                        }
                        return false;
                    }
                },
                "ready" => self.client = s(&v["clientId"]).into(),
                "waterfall" if v["event"] == "approval/request" => self.approvals.add(v),
                "waterfall" => self.answer(&v, None),
                "cancel" => {
                    self.approvals.finish(s(&v["eventId"]), true);
                }
                _ => (),
            },
            Update::Response(method, n, result) => {
                let created = if method == "workspace/create" {
                    self.creates.pop_front()
                } else {
                    None
                };
                if n != self.epoch
                    && matches!(
                        method,
                        "session/selectModel"
                            | "session/cancel"
                            | "session/resumeQueue"
                            | "permissionPresets/set"
                            | "agentPresets/select"
                    )
                {
                    return false;
                }
                if method == "session/resumeQueue" {
                    self.resuming = false;
                }
                if method == "workspace/initializeDefault" {
                    let can_select = self.can_auto_select_workspace(cx);
                    let folder = result
                        .as_ref()
                        .map_or(&Value::Null, |data| &data["workspace"]);
                    self.registry.finish_default(folder, can_select);
                    if result.is_err() {
                        self.error = "无法创建默认工作区，请通过「选择工作区」选择文件夹".into();
                    }
                    self.filter();
                    return true;
                }
                if method == "workspace/updateEnvironment" {
                    match result {
                        Ok(data) => {
                            self.registry.finish_save(&data["environment"]);
                            self.directory_edit = None;
                            self.filter();
                        }
                        Err(e) if e.is::<harness::DirectorySaveUnknown>() => {
                            self.registry.unknown_save();
                            self.directory_edit = None;
                            self.error = e.to_string();
                        }
                        Err(e) => {
                            if let Some(edit) = &mut self.directory_edit {
                                self.registry.cancel_save();
                                edit.error = e.to_string();
                            } else {
                                self.registry.reject_closed_save(e.to_string());
                            }
                        }
                    }
                    self.check_workspace();
                    return true;
                }
                if harness::setting(method) {
                    self.option_pending = None;
                    if result.is_err() {
                        self.failed_options.insert(method);
                    } else {
                        self.failed_options.remove(method);
                    }
                }
                let data = match result {
                    Ok(v) => v,
                    Err(e) => {
                        if matches!(method, "session/prompt" | "session/create") {
                            self.pending = None
                        }
                        self.error = match method {
                            "credentials/set" => {
                                "保存凭据失败，请检查当前 Harness 的凭据配置".into()
                            }
                            "session/prompt" if e.is::<reqwest::Error>() => {
                                format!("提交结果待确认，原样重试将沿用请求编号 · {e}")
                            }
                            _ => e.to_string(),
                        };
                        return true;
                    }
                };
                match method {
                    "session/list" => {
                        let sessions: Vec<_> = data["items"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter(|v| v["origin"] != "subagent")
                            .cloned()
                            .collect();
                        let titles_changed = self.results.needs_refresh(&self.sessions, &sessions);
                        self.sessions = sessions;
                        self.selected_row = self
                            .sessions
                            .iter()
                            .position(|v| v["sessionId"] == self.session);
                        self.refresh_sidebar(titles_changed, cx);
                    }
                    "session/rename" => self.refresh(),
                    "session/resumeQueue" if data["accepted"] != true => {
                        self.error = "服务未确认继续发送队列，请检查会话状态".into();
                    }
                    "workspace/create" => {
                        if let Some(id) = data["workspace"]["workspaceId"].as_str() {
                            self.registry
                                .apply(json!({"type":"upsert","workspace":data["workspace"]}));
                            self.registry.collapsed.remove(id);
                            self.filter();
                            if self.pending.is_none()
                                && created
                                    .is_some_and(|token| self.accept_created_workspace(id, token))
                            {
                                if self.session.is_empty() {
                                    self.panel(Panel::Chat, cx)
                                } else {
                                    self.select_target(String::new(), false, w, cx)
                                }
                            }
                        }
                    }
                    "schedule/list" => {
                        self.tasks = data["items"].as_array().cloned().unwrap_or_default()
                    }
                    "agentPresets/list" => {
                        self.modes = data["presets"].as_array().cloned().unwrap_or_default()
                    }
                    "agentPresets/select" => {
                        self.mode = s(&data).into();
                        self.refresh();
                    }
                    "permissionPresets/catalog" => {
                        self.permissions = data["options"].as_array().cloned().unwrap_or_default();
                        self.default_permission = s(&data["defaultPreset"]).into();
                    }
                    "permissionPresets/set" => self.permission = s(&data["currentValue"]).into(),
                    "credentials/describe" => {
                        self.key_configured = data["DEEPSEEK_API_KEY"]["configured"].as_bool()
                    }
                    "credentials/set" => {
                        self.key_configured = Some(true);
                        self.api_key = cx.new(|cx| {
                            InputState::new(w, cx)
                                .placeholder("DeepSeek API Key")
                                .masked(true)
                        });
                        self.call("models/initializeDefaultModel", json!({}));
                    }
                    "models/initializeDefaultModel" => self.call("models/catalog", json!({})),
                    "session/create" => {
                        self.refresh();
                        let text = self.pending.take();
                        let draft = self.composer.read(cx).value().to_string();
                        self.select(s(&data["sessionId"]).into(), w, cx);
                        self.drafts.remove("");
                        if let Some(file) = self.attachments.remove("") {
                            self.attachments.insert(self.session.clone(), file);
                        }
                        self.composer
                            .update(cx, |input, cx| input.set_value(draft, w, cx));
                        if let Some(text) = text {
                            self.prompt(text);
                        }
                    }
                    "session/prompt" => {
                        self.outbox.complete(&self.session);
                        self.attachments.remove(&self.session);
                        if let Some(submitted) = self.pending.take()
                            && self.composer.read(cx).value().as_ref() == submitted
                        {
                            self.composer.update(cx, |i, cx| i.set_value("", w, cx));
                        }
                    }
                    "session/selectModel" => self.model = route(&data["selected"]),
                    "models/catalog" => {
                        self.default_model = route(&data["default"]);
                        self.models.clear();
                        for g in data["groups"].as_array().into_iter().flatten() {
                            for m in g["models"].as_array().into_iter().flatten() {
                                self.models.push((s(&g["id"]).into(), s(&m["id"]).into()));
                            }
                        }
                    }
                    "settings/update" => self.call("settings/describe", json!({})),
                    "pluginManager/setPluginEnabled" => {
                        if data["application"] != "applied" {
                            self.error = format!(
                                "插件变更 · {}   {}",
                                s(&data["application"]),
                                s(&data["error"]["message"])
                            );
                        }
                        self.call("pluginManager/listPlugins", json!({}))
                    }
                    "pluginManager/listPlugins" => {
                        self.plugins = data.as_array().cloned().unwrap_or_default()
                    }
                    "settings/describe" => {
                        self.settings = data["namespaces"].as_array().cloned().unwrap_or_default()
                    }
                    _ => (),
                }
            }
            Update::Snapshot(n, timeline, model) if n == self.epoch => {
                self.loaded = true;
                self.model = route(&model["model"]);
                self.permission = s(&model["permission"]).into();
                self.mode = s(&model["mode"]).into();
                self.timeline = timeline;
                self.dirty_tail = None;
                self.wheel.clear();
                self.visible_text = Default::default();
                self.list.reset(self.timeline.rows.len());
                self.list.set_follow_mode(FollowMode::Tail);
            }
            Update::Older(n, page) if n == self.epoch => {
                self.flush_tail();
                self.loading_page = false;
                match page {
                    Ok(p) => {
                        let count = p.rows.len();
                        self.wheel.clear();
                        self.timeline.prepend(p);
                        self.list.pause_following_tail();
                        self.list.splice(0..0, count);
                    }
                    Err(e) => self.error = e.to_string(),
                }
            }
            Update::State(n, v) if n == self.epoch => {
                let running = v["running"] == true;
                let queue = v["queue"].as_array().map_or(0, Vec::len);
                if (running, queue) == (self.running, self.queue) {
                    return false;
                }
                self.running = running;
                self.queue = queue;
            }
            Update::Delta(n, f) if n == self.epoch => {
                let start = match s(&f["type"]) {
                    "chunk" => self.timeline.delta(&f["chunk"]),
                    "start" | "end" => self.timeline.finish(),
                    _ => None,
                };
                let Some(start) = start else { return false };
                self.invalidate_tail(start);
            }
            Update::Event(n, seq, kind, rows, meta) if n == self.epoch => {
                if self.timeline.last.is_some_and(|last| seq <= last) {
                    return false;
                }
                self.timeline.last = Some(seq);
                let metadata_changed = match kind.as_str() {
                    "session/title" | "turn/end" => {
                        self.refresh();
                        false
                    }
                    "model/selection" => {
                        self.model = route(&meta);
                        true
                    }
                    "permission/preset" => {
                        self.permission = s(&meta["preset"]).into();
                        true
                    }
                    "agent-preset/selected" => {
                        self.mode = s(&meta["agentPreset"]).into();
                        true
                    }
                    _ => false,
                };
                let start = self.timeline.live_start();
                let removed = matches!(
                    kind.as_str(),
                    "assistant/message" | "assistant/attempt" | "turn/end"
                ) && self.timeline.finish().is_some();
                if !removed && rows.is_empty() {
                    return metadata_changed;
                }
                self.timeline.commit(rows);
                self.invalidate_tail(start);
            }
            _ => return false,
        }
        true
    }
    fn resync(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.reconnect {
            self.connect(w, cx);
            cx.notify();
            return;
        }
        self.refresh();
        self.refresh_workspace();
        if !self.loaded && !self.session.is_empty() {
            self.select(self.session.clone(), w, cx)
        }
    }
    fn invalidate_tail(&mut self, start: usize) {
        self.dirty_tail = Some(self.dirty_tail.map_or(start, |prev| prev.min(start)));
    }
    // Each stream batch invalidates just one suffix of the measured list.
    fn flush_tail(&mut self) {
        if let Some(start) = self.dirty_tail.take() {
            let end = self.list.item_count();
            let start = start.min(end);
            self.list
                .splice(start..end, self.timeline.rows.len() - start);
        }
    }
}
fn main() {
    let host = Host::default();
    let owned = host.clone();
    gpui_platform::application()
        .with_assets(gpui_kit_assets::AllAssets)
        .run(move |cx| {
            gpui_component::init(cx);
            Theme::change(ThemeMode::Light, None, cx);
            let shutdown = owned.clone();
            cx.on_app_quit(move |_| {
                let host = shutdown.clone();
                async move { host.shutdown() }
            })
            .detach();
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit()
                }
            })
            .detach();
            let bounds = Bounds::centered(None, size(px(1200.), px(800.)), cx);
            cx.open_window(
                WindowOptions {
                    app_id: Some("io.dsh.desktop.gpui".into()),
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(680.), px(500.))),
                    ..Default::default()
                },
                move |w, cx| {
                    w.set_window_title("DSH Desktop");
                    let desktop = cx.new(|cx| Desktop::new(owned, w, cx));
                    cx.new(|cx| Root::new(desktop, w, cx))
                },
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
    host.shutdown();
}
