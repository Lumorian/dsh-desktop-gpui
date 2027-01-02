#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod aim;
mod ask;
mod bundles;
mod calls;
mod cards;
mod chat;
mod decisions;
mod delivery;
mod drafts;
mod form;
mod harness;
mod highlight;
mod instance;
mod ledger;
mod markdown;
mod perf;
mod pictures;
mod place;
#[cfg(test)]
mod screens;
mod scroll;
mod search;
mod sheet;
mod shells;
mod slash;
#[cfg(target_os = "linux")]
mod supervisor;
mod terminal;
mod timeline;
mod trace;
mod view;
#[cfg(test)]
mod window_test;
mod workspace;

use drafts::{Draft, Drafts};
use gpui::{prelude::*, *};
use gpui_component::{
    Root, Theme, ThemeMode,
    input::{InputEvent, InputState, TextareaState},
};
use harness::{Host, Job, Update};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, mpsc},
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

/// Said about what was sent when the answer is lost.
const UNKNOWN: &str = "提交结果未知，已保留草稿，请确认会话记录后重试";

#[derive(Clone, Copy, PartialEq)]
enum Connection {
    Connecting,
    Online,
    Offline,
}

#[derive(Clone, Copy, PartialEq)]
enum Subscription {
    Loading,
    Ready,
    Interrupted,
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

/// How new the plugin state of the open session is. It comes from two streams
/// and from reads that run side by side.
#[derive(Default)]
struct Projections {
    /// The record that each state belongs to, and the read that brought it. A
    /// stream counts as zero, because a read at the same record is newer.
    known: HashMap<&'static str, (u64, usize)>,
    /// Reads without an answer, in the order in which they were asked for.
    reads: HashMap<String, usize>,
    count: usize,
}

struct Desktop {
    detail: Option<timeline::Detail>,
    detail_list: ListState,
    full: Option<(String, Arc<sheet::Sheet>)>,
    full_scroll: UniformListScrollHandle,
    opened: HashMap<Arc<str>, chat::Opened>,
    pictures: pictures::Store,
    ledger: ledger::Ledger,
    form: Option<form::Form>,
    /// Settings pages that were left with unsaved edits.
    shelf: HashMap<String, form::Form>,
    bundles: bundles::Bundles,
    shells: Entity<shells::Shells>,
    /// Shows the terminals instead of the session facts.
    terminal: bool,
    dock_width: f32,
    desk: decisions::Desk,
    aim: aim::Aim,
    ask_input: Entity<TextareaState>,
    decision_focus: FocusHandle,
    overlay_focus: FocusHandle,
    trace_focus: FocusHandle,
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
    plugin_search: Entity<InputState>,
    plugin_rows: Vec<usize>,
    settings: Vec<Value>,
    /// Settings that were saved since the last list. The next one can have
    /// been read before that.
    just_saved: std::collections::HashSet<String>,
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
    slash: slash::Slash,
    cards: cards::Cards,
    /// The session plans, or will from the next step on.
    planning: bool,
    /// The last frame showed the terminal panel.
    terminal_seen: bool,
    projections: Projections,
    drafts: Drafts,
    attachment: Option<pictures::Attached>,
    /// The last draft that was put back into the composer. What is known about
    /// it holds as long as it is not edited.
    failed: Draft,
    /// How often the draft in the composer was sent or exchanged.
    switched: usize,
    /// The message that is on its way.
    pending: Option<Draft>,
    subscription: Subscription,
    creates: VecDeque<u64>,
    loading_page: bool,
    running: bool,
    queue: usize,
    resuming: bool,
    client: String,
    connection: Connection,
    approvals: delivery::Approvals,
    host: Host,
    external: Option<instance::External>,
    activations: Option<Task<()>>,
    pending_activation: Option<(instance::Incoming, u64)>,
    launch_request: instance::Request,
    generation: u64,
    restart_pending: bool,
    last_restart: Option<std::time::Instant>,
    options: delivery::SessionOptions,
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
    fn new(
        host: Host,
        external: Option<instance::External>,
        args: &[String],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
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
        let plugin_search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("搜索插件名称或包名")
                .clean_on_escape()
        });
        cx.subscribe(&plugin_search, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.filter_plugins(cx);
                cx.notify();
            }
        })
        .detach();
        let title_input = cx.new(|cx| InputState::new(window, cx).placeholder("会话标题"));
        cx.subscribe(&title_input, |this, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::PressEnter { .. }) {
                this.rename(cx)
            }
        })
        .detach();
        cx.subscribe_in(&composer, window, |this, _, e: &InputEvent, w, cx| {
            if matches!(e, InputEvent::Change) {
                this.slash_typed(cx);
                cx.notify();
            }
            if let InputEvent::PressEnter {
                shift: false,
                secondary,
            } = e
            {
                this.draft_enter(*secondary, w, cx)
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
        let trace_query = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("搜索轨迹")
                .clean_on_escape()
        });
        cx.subscribe(&trace_query, |this, query, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                this.ledger.filter.query = query.read(cx).value().to_string();
                cx.notify();
            }
        })
        .detach();
        let ask_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .placeholder("输入你的答案")
                .auto_grow(1, 6)
                .submit_on_enter(true)
        });
        cx.subscribe_in(
            &ask_input,
            window,
            |this, _, e: &InputEvent, w, cx| match e {
                InputEvent::Change => this.ask_typed(cx),
                InputEvent::PressEnter { shift: false, .. } => this.ask_enter(w, cx),
                _ => (),
            },
        )
        .detach();
        let plugin_query = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("搜索插件")
                .clean_on_escape()
        });
        cx.subscribe(&plugin_query, |_, _, e: &InputEvent, cx| {
            if matches!(e, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        let spec =
            cx.new(|cx| InputState::new(window, cx).placeholder("例如 dsh-plugin-whale-pet"));
        cx.subscribe(&spec, |this, _, e: &InputEvent, cx| match e {
            InputEvent::Change => {
                this.bundles.spec_changed();
                cx.notify();
            }
            InputEvent::PressEnter { .. } if this.aim.meant() => this.inspect_spec(cx),
            _ => (),
        })
        .detach();
        let view = cx.weak_entity();
        cx.intercept_keystrokes(move |event, _, cx| {
            let _ = view.update(cx, |this, _| this.aim.pressed(&event.keystroke.key));
        })
        .detach();
        let mut app = Self {
            form: None,
            shelf: HashMap::new(),
            bundles: bundles::Bundles::new(plugin_query, spec),
            shells: cx.new(|cx| shells::Shells::new(window, cx)),
            terminal: false,
            dock_width: 520.,
            desk: Default::default(),
            aim: Default::default(),
            ask_input,
            decision_focus: cx.focus_handle(),
            full: None,
            full_scroll: UniformListScrollHandle::new(),
            opened: HashMap::new(),
            pictures: Default::default(),
            ledger: ledger::Ledger::new(trace_query),
            overlay_focus: cx.focus_handle(),
            trace_focus: cx.focus_handle(),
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
            plugin_search,
            plugin_rows: vec![],
            settings: vec![],
            just_saved: Default::default(),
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
            slash: Default::default(),
            cards: Default::default(),
            planning: false,
            terminal_seen: false,
            projections: Default::default(),
            drafts: Drafts::default(),
            attachment: None,
            failed: Draft::default(),
            switched: 0,
            pending: None,
            subscription: Subscription::Loading,
            creates: VecDeque::new(),
            loading_page: false,
            running: false,
            queue: 0,
            resuming: false,
            client: String::new(),
            connection: Connection::Connecting,
            approvals: Default::default(),
            host,
            external,
            activations: None,
            pending_activation: None,
            launch_request: instance::Request::current(),
            generation: 0,
            restart_pending: false,
            last_restart: None,
            options: Default::default(),
            outbox: Default::default(),
            sidebar: true,
            bench: None,
            demo: false,
        };
        if perf::setup(&mut app, args, window, cx) {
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
    fn listen(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.activations.is_some() {
            return;
        }
        let Some(requests) = self
            .external
            .as_ref()
            .map(instance::External::listen)
            .or_else(|| self.host.listen())
        else {
            return;
        };
        let generation = self.generation;
        self.activations = Some(cx.spawn_in(window, async move |view, cx| {
            while let Ok(incoming) = requests.recv().await {
                let result = view.update_in(cx, |this, w, cx| {
                    // Only a bundled listener lives across connections, for
                    // exactly as long as the desktop still owns the lease.
                    if this.external.is_some() && generation != this.generation {
                        return;
                    }
                    // sender.lock serializes launches. A new request supersedes
                    // a timed-out one, and the listener offers each file once.
                    this.pending_activation = Some((incoming, this.generation));
                    if !this.client.is_empty() {
                        this.accept_activation(w, cx);
                    } else if this.connection == Connection::Offline
                        && !this.restart_pending
                        && !this.host.stopped()
                    {
                        this.connect(w, cx);
                        cx.notify();
                    }
                });
                if result.is_err() {
                    break;
                }
            }
        }));
    }
    fn stop_listening(&mut self) {
        self.activations = None;
        self.pending_activation = None;
    }
    fn accept_activation(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some((incoming, _)) = self.pending_activation.take() else {
            return;
        };
        if let Err(e) = incoming.accept(|request| {
            cx.activate(true);
            w.activate_window();
            self.launch_request.merge(request);
            self.select_requested_session(w, cx);
            if std::mem::take(&mut self.launch_request.web) {
                cx.open_url(&self.url);
            }
        }) {
            eprintln!("窗口请求确认失败 · {e}");
        }
    }
    fn session_busy(&self) -> bool {
        self.pending.is_some() || self.options.pending()
    }
    // A create response can immediately start the first prompt. Keep the target
    // until the entire write is settled and its draft belongs to the right session.
    fn select_requested_session(&mut self, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.connection != Connection::Online
            || self.session_busy()
            || self.launch_request.session.is_empty()
        {
            return false;
        }
        let id = std::mem::take(&mut self.launch_request.session);
        if id == self.session {
            // A healthy or still-loading follow must survive navigation.
            if self.panel != Panel::Chat {
                self.panel(Panel::Chat, cx);
            }
            self.retry_subscription(w, cx);
            return false;
        }
        self.select(id, w, cx);
        true
    }
    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(external) = &mut self.external
            && let Err(e) = external.register()
        {
            self.offline(format!("无法登记外部服务窗口 · {e}"), cx);
            return;
        }
        self.generation += 1;
        let generation = self.generation;
        self.restart_pending = false;
        self.connection = Connection::Connecting;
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
            drop(rx);
            // A startup failure can release immediately. A lost interaction
            // gets one second to restart under the same lease. If the child
            // is still alive, keep protecting it until it exits or we reconnect.
            let mut delayed = false;
            while view
                .update_in(cx, |this, w, cx| {
                    if generation != this.generation
                        || this.connection != Connection::Offline
                        || this.external.is_some()
                    {
                        return false;
                    }
                    if this.restart_pending && (!delayed || this.host.draining()) {
                        return true;
                    }
                    let recovering = std::mem::take(&mut this.restart_pending);
                    if recovering
                        && this
                            .last_restart
                            .is_none_or(|t| t.elapsed() >= Duration::from_secs(30))
                        && this.host.stopped()
                    {
                        this.last_restart = Some(std::time::Instant::now());
                        this.connect(w, cx);
                        cx.notify();
                        return false;
                    }
                    if this.host.release_if_stopped() {
                        this.stop_listening();
                        return false;
                    }
                    // An activation during the grace period must not try to
                    // log in to the dying Host. Try the surviving Host once,
                    // never again for the launch that triggered this login.
                    if recovering
                        && this
                            .pending_activation
                            .as_ref()
                            .is_some_and(|(_, received)| *received == generation)
                    {
                        this.connect(w, cx);
                        cx.notify();
                        return false;
                    }
                    // A live child can lose even its first interaction handshake.
                    this.listen(w, cx);
                    true
                })
                .unwrap_or(false)
            {
                async_io::Timer::after(Duration::from_secs(1)).await;
                delayed = true;
            }
        })
        .detach();
    }
    fn offline(&mut self, reason: String, cx: &App) {
        if let Some(external) = &mut self.external {
            external.offline();
            self.stop_listening();
        }
        self.jobs = None;
        self.creates.clear();
        self.client.clear();
        self.approvals = Default::default();
        self.asks_disconnected(cx);
        self.connection = Connection::Offline;
        self.subscription = Subscription::Interrupted;
        if !self.results.query.is_empty() {
            self.results.more = false;
            self.results.note = "已断开，显示上次搜索结果";
        }
        self.registry.offline();
        self.registry.cancel_save();
        self.directory_check_error.clear();
        self.directory_edit = None;
        self.loading_page = false;
        self.pictures.disconnected();
        self.bundles.disconnected();
        let forms = self.form.iter_mut().chain(self.shelf.values_mut());
        forms.for_each(form::Form::disconnected);
        self.just_saved.clear();
        self.running = false;
        self.queue = 0;
        self.resuming = false;
        // A lost response cannot confirm which setting the Host applied.
        self.options.finish(false);
        self.cards.disconnected();
        self.error = reason.clone();
        self.commands_disconnected(&reason, cx);
        self.retain_submission(format!("{reason} · {UNKNOWN}"), cx);
    }
    fn change_option(&mut self, method: &'static str, args: Value, cx: &App) {
        if self.session_busy() || self.subscription != Subscription::Ready || self.client.is_empty()
        {
            self.error = "请等待会话同步或上一次提交完成，再选择设置".into();
            return;
        }
        self.options.begin(&self.session, method);
        if self
            .jobs
            .as_ref()
            .is_some_and(|tx| tx.send(Job::Call(method, self.epoch, args)).is_ok())
        {
            self.error.clear();
        } else {
            self.offline("无法提交会话设置".into(), cx);
        }
    }
    fn blocked(&self) -> bool {
        self.demo
            || self.client.is_empty()
            || self.session_busy()
            || self.options.failed(&self.session).is_some()
            || self.resuming
            || self.slash.busy(&self.session)
            || self.attachment.as_ref().is_some_and(|file| file.reading)
            || if self.session.is_empty() {
                !self.registry.ready
            } else {
                self.subscription != Subscription::Ready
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
    fn refresh_workspace(&mut self, cx: &App) {
        self.registry.refresh_check();
        if self.error == harness::DirectorySaveUnknown::MESSAGE
            || self.error == workspace::UNCONFIRMED
        {
            self.error.clear();
        }
        self.check_workspace(cx);
    }
    fn clear_unconfirmed_warning_if_resolved(&mut self) {
        if self.error == workspace::UNCONFIRMED
            && self.registry.session_workspace() != Err(workspace::UNCONFIRMED)
        {
            self.error.clear();
        }
    }
    fn check_workspace(&mut self, cx: &App) {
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
            self.offline("无法同步工作区目录".into(), cx);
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
    fn attach(&self, w: &mut Window, cx: &mut Context<Self>) {
        if self.pending.is_some() || self.slash.routing() || self.demo {
            return;
        }
        let path = cx.prompt_for_paths(PathPromptOptions {
            directories: false,
            files: true,
            multiple: false,
            prompt: Some("添加附件 · 最多 16 MiB".into()),
        });
        let (epoch, switched) = (self.epoch, self.switched);
        cx.spawn_in(w, async move |view, cx| {
            if let Ok(Ok(Some(paths))) = path.await
                && let Some(path) = paths.into_iter().next()
            {
                let _ = view.update_in(cx, |this, w, cx| {
                    this.file_chosen(path, epoch, switched, w, cx);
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
    /// A file was chosen for a draft. It is the one of that draft from now on,
    /// and what was there before is not sent any more.
    fn file_chosen(
        &mut self,
        path: std::path::PathBuf,
        epoch: u64,
        switched: usize,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let file = pictures::Attached::chosen(path);
        // The draft can be gone before the dialog is.
        if (self.epoch, self.switched) != (epoch, switched) {
            let name = file.name();
            self.error = format!("原来的草稿已发送、切换或重新载入，没有添加「{name}」");
            cx.notify();
            return;
        }
        self.add_file(file.clone(), w, cx);
        let file = cx.background_spawn(async move { file.load() });
        cx.spawn(async move |view, cx| {
            let file = file.await;
            let _ = view.update(cx, |this, cx| this.file_read(file, cx));
        })
        .detach();
    }
    /// A chosen file is read. Its draft can be in the composer or kept for
    /// later. If neither has it, it was taken out or replaced.
    fn file_read(&mut self, file: pictures::Attached, cx: &mut Context<Self>) {
        let here = self.attachment.as_mut().filter(|chosen| **chosen == file);
        if let Some(chosen) = here.or_else(|| self.drafts.attached(&file)) {
            *chosen = file;
            cx.notify();
        }
    }
    /// Take a file along with the next message.
    fn add_file(&mut self, file: pictures::Attached, w: &mut Window, cx: &mut Context<Self>) {
        self.detach(w, cx);
        self.attachment = Some(file);
        cx.notify();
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
                    self.offline("无法提交工作区目录".into(), cx);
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
        if self.error == workspace::RESELECT || self.error == workspace::UNCONFIRMED {
            self.error.clear();
        }
        true
    }
    fn accept_created_workspace(&mut self, id: &str, token: u64) -> bool {
        if !self.registry.select_created(id, token) {
            return false;
        }
        if self.error == workspace::RESELECT || self.error == workspace::UNCONFIRMED {
            self.error.clear();
        }
        true
    }
    fn can_auto_select_workspace(&self, cx: &App) -> bool {
        workspace::can_auto_select(
            &self.session,
            self.pending.as_ref().map(|d| d.text.as_str()),
            self.composer.read(cx).text().len(),
            self.attachment.is_some(),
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
    fn filter_plugins(&mut self, cx: &App) {
        let query = self.plugin_search.read(cx).value().trim().to_lowercase();
        self.plugin_rows = self
            .plugins
            .iter()
            .enumerate()
            .filter_map(|(i, v)| {
                (query.is_empty()
                    || [
                        s(&v["moduleName"]),
                        s(&v["entryId"]),
                        view::localized(&v["title"]).unwrap_or_default(),
                    ]
                    .iter()
                    .any(|s| s.to_lowercase().contains(&query)))
                .then_some(i)
            })
            .collect();
    }
    fn panel(&mut self, panel: Panel, cx: &mut Context<Self>) {
        self.directory_edit = None;
        self.renaming = false;
        self.detail = None;
        self.full = None;
        self.confirm = None;
        self.close_form();
        self.panel = panel;
        self.refresh_panel(cx);
        cx.notify();
    }
    fn refresh_panel(&mut self, cx: &App) {
        match self.panel {
            Panel::Workspaces => self.refresh_workspace(cx),
            Panel::Tasks => self.call("schedule/list", json!({"request":{}})),
            Panel::Modes => self.call("agentPresets/list", json!({})),
            Panel::Permissions => self.call("permissionPresets/catalog", json!({})),
            Panel::Plugins => {
                self.bundles.open = None;
                self.load_bundles();
            }
            Panel::Settings => {
                self.call("settings/describe", json!({}));
                self.call("pluginManager/listPlugins", json!({}));
            }
            Panel::Models => {
                self.call("models/catalog", json!({}));
                self.call("credentials/describe", json!({"refs":["DEEPSEEK_API_KEY"]}));
            }
            _ => (),
        }
    }
    fn written(&self, cx: &App) -> Draft {
        let text = self.composer.read(cx).value().to_string();
        let mut draft = Draft {
            meant: self.slash.meant(&text).cloned(),
            text,
            file: self.attachment.clone(),
            ..Draft::default()
        };
        if self.session.is_empty() && !draft.empty() {
            draft.model = self.new_model.clone();
            draft.permission = self.permission.clone();
            draft.mode = self.mode.clone();
        }
        draft.recall(&self.failed);
        draft
    }
    /// The draft in the composer is on its way, and what is known about it
    /// went along. What is typed or chosen from now on is another one. Only
    /// its name goes on to stand for the same.
    fn draft_sent(&mut self, sent: &Draft) {
        self.slash.closed = sent.text.clone();
        self.failed = Draft::default();
        self.switched += 1;
    }
    /// Put a draft into the composer, to go on at its end. Text before the
    /// slash would turn a command into a message. Its menu only opens when
    /// the user types, because it covers the button that was just clicked.
    fn show_draft(&mut self, draft: Draft, w: &mut Window, cx: &mut Context<Self>) {
        self.switched += 1;
        self.slash.closed = draft.text.clone();
        self.slash.meant.clone_from(&draft.meant);
        self.attachment = draft.file.clone();
        self.composer.update(cx, |input, cx| {
            input.set_value(draft.text.clone(), w, cx);
            let end = input.text().len();
            input.set_selected_range(end..end, cx);
        });
        self.failed = draft;
    }
    /// What the composer of a session holds. If it is not open, this takes it
    /// out of the drafts.
    fn editor(&mut self, session: &str, cx: &App) -> Draft {
        if session == self.session {
            self.written(cx)
        } else {
            self.drafts.restore(session)
        }
    }
    /// What a session sent is done, and leaves its composer.
    fn used_up(&mut self, session: &str, sent: &Draft, w: &mut Window, cx: &mut Context<Self>) {
        let mut editor = self.editor(session, cx);
        if let Some(file) = editor.take_out(sent) {
            file.release(w, cx);
        }
        if session != self.session {
            self.drafts.save(session, editor);
            return;
        }
        self.attachment = editor.file;
        if self.composer.read(cx).value() != editor.text {
            self.composer
                .update(cx, |input, cx| input.set_value("", w, cx));
        }
    }
    /// Keep what a session sent, with the reason. The next text may be in its
    /// composer by now, and stays there.
    fn keep(&mut self, session: &str, sent: Draft, cx: &App) {
        let note = sent.note.clone();
        let open = session == self.session;
        let mut editor = self.editor(session, cx);
        if let Some(sent) = editor.give_back(sent) {
            self.drafts.save(session, sent);
        } else if open {
            self.switched += 1;
        }
        if open {
            // Another line that failed can be in the composer. Then this reason
            // is said beside the button that brings its own line back.
            if editor.note.is_empty() || editor.note == note {
                self.error = note;
            }
            self.attachment = editor.file.clone();
            self.slash.meant.clone_from(&editor.meant);
            self.failed = editor;
        } else {
            self.drafts.save(session, editor);
        }
    }
    /// There is nobody to send it.
    fn not_taken(&mut self, sent: Draft, reason: &str, cx: &App) {
        self.not_sent(sent, reason.into(), cx);
        self.offline(reason.into(), cx);
    }
    /// A message that did not arrive, or nobody knows.
    fn retain_submission(&mut self, note: String, cx: &App) {
        if let Some(sent) = self.pending.take() {
            self.not_sent(sent, note, cx);
        }
    }
    /// What was sent just now must not change any more.
    fn sending(&self) -> bool {
        self.session_busy() || self.slash.busy(&self.session)
    }
    fn switch_draft(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.sending() {
            return;
        }
        let current = self.written(cx);
        if let Some(draft) = self.drafts.switch(&self.session, current) {
            if self.session.is_empty() {
                self.new_model = draft.model.clone();
                self.permission = draft.permission.clone();
                self.mode = draft.mode.clone();
            }
            // What is said about one text does not hold for the other.
            if !draft.note.is_empty() || self.error == self.failed.note {
                self.error = draft.note.clone();
            }
            self.show_draft(draft, w, cx);
            self.composer.update(cx, |input, cx| input.focus(w, cx));
            cx.notify();
        }
    }
    fn select(&mut self, id: String, w: &mut Window, cx: &mut Context<Self>) {
        let choice = id != self.session;
        self.select_target(id, choice, w, cx);
    }
    fn select_target(&mut self, id: String, choice: bool, w: &mut Window, cx: &mut Context<Self>) {
        if self.session_busy() {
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
        self.stop_routing(cx);
        let draft = self.written(cx);
        self.drafts.save(&self.session, draft);
        if choice {
            self.registry.mark_choice();
        }
        self.cards.switch(&self.session, &id);
        self.desk.leave();
        self.session = id;
        self.selected_row = self
            .sessions
            .iter()
            .position(|v| v["sessionId"] == self.session);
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
        });
        self.slash.reset();
        let draft = self.drafts.restore(&self.session);
        self.error = draft.note.clone();
        self.show_draft(draft, w, cx);
        self.timeline = Timeline::default();
        self.opened.clear();
        self.ledger.reset();
        self.full = None;
        self.wheel.clear();
        self.visible_text = Default::default();
        self.list.reset(0);
        self.dirty_tail = None;
        self.follow(w, cx);
    }
    fn retry_subscription(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.connection == Connection::Online
            && !self.session.is_empty()
            && !self.session_busy()
            && self.subscription == Subscription::Interrupted
        {
            // Keep the composer, attachments, outbox and failed setting checks.
            self.follow(w, cx);
        }
    }
    fn follow(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.epoch += 1;
        self.subscription = Subscription::Loading;
        // Retain the visible rows during a retry, but only the new snapshot
        // can supply a cursor for this epoch (including clicks from old frames).
        self.timeline.before = None;
        self.loading_page = false;
        self.running = false;
        self.queue = 0;
        self.resuming = false;
        self.loading_page = false;
        self.model.clear();
        self.new_model = None;
        self.permission.clear();
        self.mode.clear();
        self.planning = false;
        self.projections = Default::default();
        self.inspector &= self.terminal && !self.session.is_empty();
        self.sync_shells(cx);
        self.sync_ask(w, cx);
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
            && self.attachment.is_none()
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
    fn send(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.blocked() || self.panel != Panel::Chat {
            return;
        }
        let mut sent = self.written(cx);
        if sent.empty() {
            return;
        }
        // Once it is sent, it is not a copy any more.
        sent.copy = None;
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
            self.draft_sent(&sent);
            if self.jobs.as_ref().is_some_and(|tx| {
                tx.send(Job::Begin(
                    self.epoch,
                    request,
                    self.new_model.clone(),
                    self.permission.clone(),
                ))
                .is_ok()
            }) {
                self.pending = Some(sent);
            } else {
                self.not_taken(sent, "无法创建会话", cx);
            }
        } else {
            self.draft_sent(&sent);
            self.submit(sent, w, cx);
        }
        cx.notify();
    }
    fn prompt(&mut self, mut sent: Draft, cx: &App) {
        let version = sent.file.as_ref().map(pictures::Attached::version);
        let request_id = *sent
            .request
            .get_or_insert_with(|| self.outbox.request(&self.session, &sent.text, version));
        if !self.jobs.as_ref().is_some_and(|tx| {
            tx.send(Job::Prompt(
                self.epoch,
                self.session.clone(),
                sent.text.clone(),
                sent.file.clone(),
                request_id,
            ))
            .is_ok()
        }) {
            self.not_taken(sent, "无法发送，已保留草稿", cx);
            return;
        }
        self.pending = Some(sent);
        self.wheel.clear();
        self.list.set_follow_mode(FollowMode::Tail);
    }
    fn answer(&mut self, event: &Value, decision: Option<&str>, cx: &App) {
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
            self.offline("授权连接已断开，请重新连接".into(), cx);
        }
    }
    fn apply(&mut self, msg: Update, w: &mut Window, cx: &mut Context<Self>) -> bool {
        match msg {
            Update::Ready(url) => {
                let first = self.url.is_empty();
                self.url = url;
                self.connection = Connection::Online;
                self.error = self.written(cx).note;
                let page = self.form.as_ref().map(|form| (self.panel, form.ns.clone()));
                let request = std::mem::take(&mut self.launch_request);
                if !request.session.is_empty() {
                    self.select(request.session, w, cx);
                } else if !first {
                    // Restore subscriptions without navigating away from the
                    // user's panel or replacing the composer.
                    if !self.session.is_empty() {
                        self.follow(w, cx);
                    }
                    self.refresh_panel(cx);
                } else if let Ok(id) = std::env::var("DSH_SESSION")
                    && !id.is_empty()
                {
                    self.select(id, w, cx);
                }
                if request.web {
                    cx.open_url(&self.url);
                }
                if let Some((panel, ns)) = page {
                    self.panel(panel, cx);
                    self.open_form(&ns, w, cx);
                }
                self.pictures_connected();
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
                    Ok(true) => self.check_workspace(cx),
                    Err(e) => {
                        self.directory_check_error = format!("工作区目录尚未确认，请刷新重试 · {e}")
                    }
                }
                self.clear_unconfirmed_warning_if_resolved();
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
                let can_select = self.can_auto_select_workspace(cx);
                let archive_changed = self.registry.apply_with_selection(v, can_select);
                // Subscribe before requesting the default. Otherwise a deletion
                // between the RPC and the first baseline has no remove frame.
                if self.registry.ready
                    && std::mem::take(&mut self.initialize_default)
                    && self.session.is_empty()
                {
                    self.registry.begin_default();
                    self.call("workspace/initializeDefault", json!({}));
                }
                self.check_workspace(cx);
                self.clear_unconfirmed_warning_if_resolved();
                self.refresh_sidebar(archive_changed, cx);
            }
            Update::Answered(client, event, result) => {
                if client != self.client {
                    return false;
                }
                let error = result.err().map(|e| e.to_string());
                if !self.approvals.finish(&event, error.is_none()) {
                    self.ask_answered(&event, error, w, cx);
                } else if let Some(e) = error {
                    self.error = format!("授权提交失败，请重试 · {e}");
                }
            }
            Update::Failed(e) => self.offline(e, cx),
            Update::Disconnected(0, e) => {
                self.offline(format!("连接中断 · {e}"), cx);
                self.restart_pending = self.external.is_none();
            }
            Update::Disconnected(n, e) if n == self.epoch => {
                self.subscription = Subscription::Interrupted;
                self.error = format!("会话订阅中断 · {e}");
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
                        if matches!(
                            event,
                            "commands/change" | "agent-preset/selected" | "plugin-manager/changed"
                        ) {
                            self.commands_changed(cx);
                        }
                        if event == "plugin-manager/changed" {
                            self.plugins_changed(cx);
                            self.read_projections();
                        }
                        for &method in delivery::refresh_for(event) {
                            match method {
                                "session/list" => self.refresh(),
                                "credentials/describe" if self.panel == Panel::Models => {
                                    self.call(method, json!({"refs":["DEEPSEEK_API_KEY"]}))
                                }
                                "schedule/list" if self.panel == Panel::Tasks => {
                                    self.call(method, json!({"request":{}}))
                                }
                                "settings/describe"
                                | "pluginManager/listPlugins"
                                | "pluginManager/listBundles"
                                    if matches!(self.panel, Panel::Settings | Panel::Plugins) =>
                                {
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
                "ready" => {
                    self.client = s(&v["clientId"]).into();
                    self.sync_shells(cx);
                    if !self.client.is_empty() {
                        self.listen(w, cx);
                        self.accept_activation(w, cx);
                    }
                }
                "waterfall" if v["event"] == "approval/request" => self.approvals.add(v),
                "waterfall" if v["event"] == "user-questions/request" => {
                    match ask::Ask::request(&v) {
                        Some(ask) => self.add_ask(ask, w, cx),
                        None => self.answer(&v, None, cx),
                    }
                }
                "waterfall" => self.answer(&v, None, cx),
                "cancel" => {
                    let event = s(&v["eventId"]);
                    if !self.approvals.finish(event, true) {
                        self.close_ask(event, false, w, cx);
                    }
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
                            | "commands/list"
                            | "skills/list"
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
                    self.check_workspace(cx);
                    return true;
                }
                if method == "commands/list" {
                    self.commands_loaded(result, w, cx);
                    return true;
                }
                if method == "skills/list" {
                    self.skills_loaded(result, w, cx);
                    return true;
                }
                if method.starts_with("pluginManager/") {
                    let result = result.as_ref().map(Value::clone).map_err(|e| e.to_string());
                    if self.bundle_reply("", method, &result, cx) {
                        return true;
                    }
                }
                if harness::setting(method) {
                    self.options.finish(result.is_ok());
                }
                let data = match result {
                    Ok(v) => v,
                    Err(e) => {
                        let error = match method {
                            "workspace/initializeDefault" => {
                                "无法创建默认工作区，请通过「选择工作区」选择文件夹".into()
                            }
                            "credentials/set" => {
                                "保存凭据失败，请检查当前 Harness 的凭据配置".into()
                            }
                            "session/prompt" if e.is::<reqwest::Error>() => {
                                format!("提交结果待确认，原样重试将沿用请求编号 · {e}")
                            }
                            _ => e.to_string(),
                        };
                        let sends = matches!(method, "session/prompt" | "session/create");
                        if sends && self.pending.is_some() {
                            self.retain_submission(error, cx);
                        } else {
                            self.error = if self.select_requested_session(w, cx) {
                                format!("切换前的会话 · {error}")
                            } else {
                                error
                            };
                        }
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
                        let sent = self.pending.take();
                        self.select(s(&data["sessionId"]).into(), w, cx);
                        // Move just the active draft into the new session.
                        let draft = self.drafts.restore("");
                        self.show_draft(draft, w, cx);
                        if let Some(sent) = sent {
                            self.submit(sent, w, cx);
                        }
                    }
                    "session/prompt" => {
                        self.outbox.complete(&self.session);
                        if let Some(sent) = self.pending.take() {
                            let session = self.session.clone();
                            if let Some(request) = sent.request {
                                self.drafts.arrived(&session, request);
                            }
                            self.used_up(&session, &sent, w, cx);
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
                        self.error = match s(&data["application"]) {
                            "applied" => String::new(),
                            "restart-required" => "插件配置已保存，重启当前 Harness 后生效".into(),
                            "overridden" => "插件配置已被其他配置覆盖".into(),
                            "cancelled" => "已取消插件变更".into(),
                            _ => format!(
                                "插件变更失败，请在 Harness 中检查 · {}",
                                s(&data["error"]["code"])
                            ),
                        };
                        self.call("pluginManager/listPlugins", json!({}))
                    }
                    "pluginManager/listPlugins" => {
                        self.plugins = data.as_array().cloned().unwrap_or_default();
                        self.filter_plugins(cx);
                    }
                    "settings/describe" => {
                        let views = data["namespaces"].as_array().cloned().unwrap_or_default();
                        self.settings_listed(views, w, cx);
                    }
                    _ => (),
                }
                self.select_requested_session(w, cx);
            }
            Update::Snapshot(n, timeline, model) if n == self.epoch => {
                self.subscription = Subscription::Ready;
                self.loading_page = false;
                self.model = route(&model["model"]);
                self.permission = s(&model["permission"]).into();
                self.mode = s(&model["mode"]).into();
                self.timeline = timeline;
                self.history_opened();
                self.ledger.stale();
                self.dirty_tail = None;
                self.wheel.clear();
                self.visible_text = Default::default();
                self.list.reset(self.timeline.rows.len());
                self.list.set_follow_mode(FollowMode::Tail);
                let seq = model["asOf"].as_u64().unwrap_or_default();
                self.projected((seq, 0), &model, w, cx);
                self.results_read(None, w, cx);
            }
            Update::Older(n, before, page)
                if n == self.epoch && self.timeline.before == Some(before) && self.loading_page =>
            {
                self.flush_tail();
                self.loading_page = false;
                match page {
                    Ok(p) => {
                        self.wheel.clear();
                        let change = self.timeline.prepend(p);
                        self.list.pause_following_tail();
                        for index in change.removed {
                            self.list.splice(index..index + 1, 0);
                        }
                        self.list.splice(0..0, change.added);
                        self.results_read(None, w, cx);
                    }
                    Err(e) => self.error = e.to_string(),
                }
            }
            Update::State(n, v) if n == self.epoch => {
                let running = v["running"] == true;
                // Notices for the model also wait there.
                let message = |item: &&Value| item["placement"] != "context";
                let queue = v["queue"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(message)
                    .count();
                if (running, queue) == (self.running, self.queue) {
                    return false;
                }
                self.running = running;
                self.queue = queue;
            }
            Update::Delta(n, f) if n == self.epoch => {
                match s(&f["type"]) {
                    // Laid out once per batch in flush_tail().
                    "chunk" => return self.timeline.delta(&f["chunk"]),
                    "start" | "end" => match self.timeline.finish() {
                        Some(start) => self.invalidate_tail(start),
                        None => return false,
                    },
                    _ => return false,
                }
            }
            Update::Event(n, seq, kind, batch, meta) if n == self.epoch => {
                if self.timeline.last.is_some_and(|last| seq <= last) {
                    return false;
                }
                self.timeline.last = Some(seq);
                if kind == "turn/end" {
                    self.turn_ended(seq, w, cx);
                }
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
                    // The card of a request goes by these, and by how far the
                    // history was read.
                    "approval/asked" | "approval/decided" => true,
                    _ => self.approvals.await_record(seq),
                };
                if matches!(
                    kind.as_str(),
                    "assistant/message" | "assistant/attempt" | "turn/end"
                ) && !batch.replacement
                    && let Some(start) = self.timeline.finish()
                {
                    self.invalidate_tail(start);
                }
                let result = batch.result();
                let changed = self.timeline.commit(batch);
                if let Some(call) = result {
                    self.results_read(Some(&call), w, cx);
                }
                if let Some(start) = changed {
                    self.invalidate_tail(start);
                } else if !metadata_changed && self.dirty_tail.is_none() {
                    return self.panel == Panel::Trace;
                }
            }
            Update::Projections(n, seq, values) if n == self.epoch => {
                self.projected((seq, 0), &values, w, cx);
            }
            Update::Watched(key, Some(value)) => self.ask_frame(&key, &value),
            Update::Watched(key, None) => self.ask_unwatched(&key, cx),
            Update::Long(subject, method, result) => match method {
                "commands/execute" => self.command_done(&subject, result, w, cx),
                "session.export" => self.archive_saved(&subject, result, cx),
                "session/projections" => {
                    let values = result.unwrap_or_default();
                    // A session that is gone has no state.
                    let seq = values["asOf"].as_u64();
                    // Another session can be open by now.
                    let read = self.projections.reads.remove(&subject);
                    if let (Some(seq), Some(read)) = (seq, read) {
                        self.projected((seq, read), &values, w, cx);
                    }
                    self.card_confirmed(&subject, seq.is_some(), cx);
                }
                "settings/mutate" => self.form_saved(&subject, result, w, cx),
                "userQuestions/answer" => self.late_answered(&subject, result, w, cx),
                "userQuestions/holdTimeout" => self.hold_replied(&subject, result),
                _ if method.starts_with("pluginManager/") => {
                    let result = result.map_err(|e| e.to_string());
                    self.bundle_reply(&subject, method, &result, cx);
                }
                _ => self.card_reply(&subject, method, result, cx),
            },
            Update::Picture(id, result) => self.picture_loaded(id, result),
            _ => return false,
        }
        true
    }
    /// Session state that plugins publish beside the conversation. An older
    /// value can arrive last.
    fn projected(
        &mut self,
        from: (u64, usize),
        values: &Value,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for key in harness::PROJECTIONS {
            // A missing key has not changed. Null means the plugin is gone.
            let Some(value) = values.get(key) else {
                continue;
            };
            let known = self.projections.known.entry(key).or_default();
            if from < *known {
                continue;
            }
            *known = from;
            match key {
                "inbox" => self.inbox_changed(from.0, value, w, cx),
                "userQuestions" => self.continued_questions(from.0, value, w, cx),
                "actionCards" => self.cards_changed(value),
                // A pending change takes effect with the next step.
                _ => self.planning = (value["active"] == true) != (value["pending"] == true),
            }
        }
    }
    /// The Harness does not say when a plugin takes its state away. Returns
    /// the request.
    fn read_projections(&mut self) -> Option<String> {
        let request = uuid::Uuid::new_v4().to_string();
        let args = json!({"request":{"sessionId":self.session}});
        if self.session.is_empty()
            || !self.start(request.clone(), "session/projections", args, None)
        {
            return None;
        }
        self.projections.count += 1;
        let count = self.projections.count;
        self.projections.reads.insert(request.clone(), count);
        Some(request)
    }
    /// Told by each frame, which alone knows what fits into the window.
    fn terminal_seen(&mut self, seen: bool, cx: &mut Context<Self>) {
        if self.terminal_seen != seen {
            self.terminal_seen = seen;
            let view = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = view.update(cx, |this, cx| this.sync_shells(cx));
            });
        }
    }
    /// Connect the terminal panel only while it is on screen.
    fn sync_shells(&mut self, cx: &mut Context<Self>) {
        let open = self.terminal_seen && !self.client.is_empty();
        let (url, session) = if open {
            (self.url.clone(), self.session.clone())
        } else {
            Default::default()
        };
        self.shells
            .update(cx, |shells, cx| shells.follow(&url, &session, cx));
    }
    fn toggle_terminal(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        // The panel stands beside a conversation.
        if self.session.is_empty() || self.demo || !matches!(self.panel, Panel::Chat | Panel::Trace)
        {
            return;
        }
        let show = !(self.inspector && self.terminal);
        self.inspector = show;
        self.terminal = show;
        if show && w.viewport_size().width < px(1000.) {
            self.sidebar = false;
        }
        self.shells.update(cx, |shells, _| shells.toggled(show));
        if show {
            let focus = self.shells.read(cx).focus.clone();
            w.focus(&focus, cx);
        } else {
            self.composer.update(cx, |input, cx| input.focus(w, cx));
        }
        cx.notify();
    }
    fn resync(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.connection == Connection::Offline {
            self.connect(w, cx);
            cx.notify();
            return;
        }
        self.refresh();
        self.refresh_workspace(cx);
        self.retry_subscription(w, cx);
    }
    fn invalidate_tail(&mut self, start: usize) {
        self.dirty_tail = Some(self.dirty_tail.map_or(start, |prev| prev.min(start)));
    }
    // Each stream batch invalidates just one suffix of the measured list.
    fn flush_tail(&mut self) {
        if let Some(start) = self.timeline.settle() {
            self.invalidate_tail(start);
        }
        if let Some(start) = self.dirty_tail.take() {
            let end = self.list.item_count();
            let start = start.min(end);
            self.list
                .splice(start..end, self.timeline.rows.len() - start);
        }
    }
}
fn main() -> anyhow::Result<()> {
    #[cfg(target_os = "linux")]
    if std::env::args_os().nth(1).as_deref() == Some(supervisor::FLAG.as_ref()) {
        return supervisor::run(harness::launcher()?);
    }
    let home = instance::home()?;
    let (owner, external) = match instance::startup(&home)? {
        instance::Startup::Forwarded => return Ok(()),
        instance::Startup::Primary(owner) => (Some(owner), None),
        instance::Startup::External(window) => (None, Some(window)),
        instance::Startup::Standalone => (None, None),
    };
    let host = Host::new(home, owner);
    let owned = host.clone();
    highlight::warm_up();
    gpui_platform::application()
        .with_assets(gpui_kit_assets::AllAssets)
        .run(move |cx| {
            gpui_component::init(cx);
            shells::bind_keys(cx);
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
                    let args: Vec<_> = std::env::args().skip(1).collect();
                    let desktop = cx.new(|cx| Desktop::new(owned, external, &args, w, cx));
                    cx.new(|cx| Root::new(desktop, w, cx))
                },
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
    host.shutdown();
    Ok(())
}
