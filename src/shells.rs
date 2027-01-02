//! The terminal panel: tabs of a session, the screen, keys and input method.
use super::*;
use crate::{
    terminal::{
        BACKGROUND, Cursor, FOREGROUND, Info, Limits, Link, Modifiers as Held, Run, Screen, Signal,
        encode, mouse,
    },
    view::*,
};
use alacritty_terminal::{term::TermMode, vte::ansi::CursorShape};
use gpui_component::input::Input;
use std::{cell::Cell, ops::Range, rc::Rc};

const SIZE: f32 = 13.;
const HEIGHT: f32 = 18.;
const PADDING: f32 = 8.;
/// How long a composition that was broken off can still be committed.
const LATE: Duration = Duration::from_millis(500);

actions!(terminal, [Tab, BackTab, Copy, Paste, Toggle]);

pub fn bind_keys(cx: &mut App) {
    let here = Some("Terminal");
    cx.bind_keys([
        // Root uses Tab to move the focus. A shell needs it for completion.
        KeyBinding::new("tab", Tab, here),
        KeyBinding::new("shift-tab", BackTab, here),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-c", Copy, here),
        #[cfg(target_os = "macos")]
        KeyBinding::new("cmd-v", Paste, here),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-c", Copy, here),
        #[cfg(not(target_os = "macos"))]
        KeyBinding::new("ctrl-shift-v", Paste, here),
        KeyBinding::new("ctrl-`", Toggle, None),
    ]);
    // Root also binds Ctrl+C to copying. In a shell it interrupts.
    #[cfg(not(target_os = "macos"))]
    cx.bind_keys([KeyBinding::new("ctrl-c", NoAction, here)]);
}

#[derive(Clone, Copy, Default)]
struct Metrics {
    bounds: Bounds<Pixels>,
    cell: f32,
}
struct Shell {
    path: String,
    name: String,
}
/// Where the user turned to. What they write goes to no other terminal.
#[derive(Default, PartialEq)]
enum Turned {
    /// To the one that opens next.
    #[default]
    Next,
    One(String),
    /// To one that did not open.
    Nowhere,
}
/// What the input method writes belongs to the terminal in which it was begun,
/// whichever is open when it is done.
struct Composition {
    terminal: String,
    /// When it was broken off. X11 can commit it all the same.
    over: Option<std::time::Instant>,
}

pub struct Shells {
    url: String,
    session: String,
    link: Option<Link>,
    generation: u64,
    roster: Vec<Info>,
    held: Vec<String>,
    active: Option<Screen>,
    /// Another one can be open by itself, for example when this was closed
    /// elsewhere.
    turned: Turned,
    /// The tab that was open last, by session.
    last: HashMap<String, String>,
    /// Counts attachments, so late frames of an old one are ignored.
    attachment: u64,
    shells: Option<Vec<Shell>>,
    /// The Harness tells them before the first terminal, see `Link::open`.
    limits: Option<Limits>,
    choosing: bool,
    creating: bool,
    /// Start a shell if the session turns out to have none.
    wanted: bool,
    /// The terminal whose hand-back has to be confirmed.
    confirming: Option<String>,
    /// The open terminal is handed back when all input has arrived, and
    /// whether the user confirmed it.
    handing: Option<bool>,
    lost: bool,
    error: String,
    title: Entity<InputState>,
    renaming: bool,
    metrics: Rc<Cell<Metrics>>,
    composition: Option<Composition>,
    /// What is shown of it at the cursor.
    marked: String,
    dragging: bool,
    wheel: f32,
    pub focus: FocusHandle,
}

impl Shells {
    pub fn new(w: &mut Window, cx: &mut Context<Self>) -> Self {
        let title = cx.new(|cx| InputState::new(w, cx).placeholder("终端名称"));
        cx.subscribe(&title, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.rename(cx);
            }
        })
        .detach();
        let focus = cx.focus_handle();
        // From now on, the input method writes for something else.
        cx.on_blur(&focus, w, |this, _, cx| this.break_off(cx))
            .detach();
        Self {
            url: String::new(),
            session: String::new(),
            link: None,
            generation: 0,
            roster: Vec::new(),
            held: Vec::new(),
            active: None,
            turned: Turned::default(),
            last: HashMap::new(),
            attachment: 0,
            shells: None,
            limits: None,
            choosing: false,
            creating: false,
            wanted: false,
            confirming: None,
            handing: None,
            lost: false,
            error: String::new(),
            title,
            renaming: false,
            metrics: Rc::default(),
            composition: None,
            marked: String::new(),
            dragging: false,
            wheel: 0.,
            focus,
        }
    }
    /// Show the terminals of a session. An empty one closes the connection,
    /// the processes keep running in the Harness.
    pub fn follow(&mut self, url: &str, session: &str, cx: &mut Context<Self>) {
        if self.link.is_some() && !self.lost && self.session == session && self.url == url {
            return;
        }
        self.generation += 1;
        (self.url, self.session) = (url.into(), session.into());
        self.link = None;
        self.roster.clear();
        self.held.clear();
        self.active = None;
        self.shells = None;
        self.limits = None;
        self.choosing = false;
        self.not_created();
        self.confirming = None;
        self.renaming = false;
        self.lost = false;
        self.error.clear();
        self.marked.clear();
        cx.notify();
        if url.is_empty() || session.is_empty() {
            return;
        }
        let (link, signals) = Link::open(url.into(), session.into());
        link.call("terminal/shells", json!({"agentId":session}));
        self.link = Some(link);
        let generation = self.generation;
        cx.spawn(async move |view, cx| {
            while let Ok(first) = signals.recv().await {
                let open = view.update(cx, |this, cx| {
                    if generation != this.generation {
                        return false;
                    }
                    this.signal(first, cx);
                    // Bound the work of one frame, a program can print faster
                    // than any screen shows.
                    let start = std::time::Instant::now();
                    while start.elapsed() < Duration::from_millis(6)
                        && let Ok(next) = signals.try_recv()
                    {
                        this.signal(next, cx);
                    }
                    cx.notify();
                    true
                });
                if !open.unwrap_or(false) {
                    break;
                }
                async_io::Timer::after(Duration::from_millis(8)).await;
            }
        })
        .detach();
    }
    /// The user opened or closed the panel. What they write then is for the
    /// terminal that it shows.
    pub fn toggled(&mut self, show: bool) {
        self.wanted = show;
        if show {
            let open = self.active.as_ref().map(|screen| screen.info.id.clone());
            self.turned = open.map_or(Turned::Next, Turned::One);
        }
    }
    fn turn_to(&mut self, id: &str, w: &mut Window, cx: &mut Context<Self>) {
        w.focus(&self.focus, cx);
        self.turned = Turned::One(id.into());
        if !self.shows(id) {
            self.attach(id.into(), cx);
        }
    }
    /// Whether the user turned to the terminal that is open.
    fn meant(&self) -> bool {
        matches!(&self.turned, Turned::One(id) if self.shows(id))
    }
    /// The terminal that the user waits for does not come.
    fn not_created(&mut self) {
        if std::mem::take(&mut self.creating) && self.turned == Turned::Next {
            self.turned = Turned::Nowhere;
        }
    }
    fn stream(&self) -> String {
        format!("attach-{}", self.attachment)
    }
    fn signal(&mut self, signal: Signal, cx: &mut Context<Self>) {
        match signal {
            Signal::Item(stream, value) if stream == "roster" => self.list(&value, cx),
            Signal::Item(stream, value) if stream == self.stream() => {
                let Some(screen) = &mut self.active else {
                    return;
                };
                let items = screen.frame(&value);
                let broken = screen.broken;
                let cut = std::mem::take(&mut screen.cut);
                if value["type"] == "snapshot" {
                    self.error.clear();
                    self.fit();
                }
                if let Some(link) = &self.link {
                    link.items(&stream, items);
                }
                if cut {
                    self.error = "终端已交还给 Agent，还没有发出的输入不再发送。".into();
                }
                if broken {
                    self.attach_again();
                }
                self.hand_over();
            }
            Signal::Closed(stream, reason) if stream == self.stream() => {
                if let Some(screen) = &mut self.active {
                    screen.detach();
                }
                // A flood of output can outrun this client. The next
                // attachment starts from the current screen.
                if reason.contains("exceeded its buffer") {
                    self.attach_again();
                } else if !reason.is_empty() {
                    self.error = reason;
                }
            }
            Signal::Reply(method, id, result) => self.reply(method, id, result, cx),
            Signal::Lost(reason) => {
                self.lost = true;
                self.error = format!("终端连接已断开 · {reason}");
                if let Some(screen) = &mut self.active {
                    screen.detach();
                }
            }
            _ => (),
        }
    }
    fn list(&mut self, value: &Value, cx: &mut Context<Self>) {
        self.roster = value
            .as_array()
            .into_iter()
            .flatten()
            .map(Info::read)
            .collect();
        let Some(link) = &self.link else { return };
        // A hold keeps the Harness from reclaiming an idle shell.
        for info in &self.roster {
            if !self.held.contains(&info.id) {
                let args = json!({"sessionId":self.session,"id":info.id});
                link.subscribe(&format!("hold-{}", info.id), "terminal/retain", args);
                self.held.push(info.id.clone());
            }
        }
        self.held
            .retain(|id| self.roster.iter().any(|info| info.id == *id));
        let gone = self
            .active
            .as_ref()
            .is_some_and(|screen| !self.roster.iter().any(|info| info.id == screen.info.id));
        if gone {
            self.active = None;
            self.renaming = false;
            self.confirming = None;
        }
        let last = self.last.get(&self.session);
        let last = self.roster.iter().find(|info| Some(&info.id) == last);
        if self.active.is_none()
            && !self.creating
            && let Some(info) = last.or(self.roster.last())
        {
            self.attach(info.id.clone(), cx);
        }
        if std::mem::take(&mut self.wanted) && self.roster.is_empty() {
            self.start(None, cx);
        }
    }
    fn attach(&mut self, id: String, cx: &mut Context<Self>) {
        let Some((link, limits)) = self.link.as_ref().zip(self.limits) else {
            return;
        };
        link.unsubscribe(&format!("attach-{}", self.attachment));
        self.attachment += 1;
        let info = self
            .roster
            .iter()
            .find(|info| info.id == id)
            .cloned()
            .unwrap_or(Info {
                id: id.clone(),
                running: true,
                ..Info::default()
            });
        // Keep the old picture until the new one arrives.
        match &mut self.active {
            Some(screen) if screen.info.id == id => screen.detach(),
            _ => {
                self.active.insert(Screen::new(info)).limits = limits;
                self.marked.clear();
            }
        }
        if self.turned == Turned::Next {
            self.turned = Turned::One(id.clone());
        }
        self.last.insert(self.session.clone(), id.clone());
        self.renaming = false;
        self.confirming = None;
        self.handing = None;
        self.error.clear();
        let args = json!({"agentId":self.session,"id":id});
        link.subscribe(&self.stream(), "terminal/attach", args);
        cx.notify();
    }
    fn attach_again(&mut self) {
        let Some((link, screen)) = self.link.as_ref().zip(self.active.as_mut()) else {
            return;
        };
        link.unsubscribe(&format!("attach-{}", self.attachment));
        self.attachment += 1;
        screen.detach();
        // What waited is lost, so the user has to look at it first.
        self.handing = None;
        let args = json!({"agentId":self.session,"id":screen.info.id});
        let stream = format!("attach-{}", self.attachment);
        link.subscribe(&stream, "terminal/attach", args);
    }
    fn reply(
        &mut self,
        method: &str,
        id: String,
        result: anyhow::Result<Value>,
        cx: &mut Context<Self>,
    ) {
        let value = match result {
            Ok(value) => value,
            Err(e) => {
                if matches!(method, "terminal/environment" | "terminal/create") {
                    self.not_created();
                }
                // Without the list, the default shell can still be started.
                // What concerns another tab would be read as about this one.
                let here = matches!(method, "terminal/create" | "terminal/close");
                if method != "terminal/shells" && (here || self.shows(&id)) {
                    let mut text = e.to_string();
                    if method == "terminal/close" {
                        let closed = self.roster.iter().find(|info| info.id == id);
                        let title = closed.map_or("", |info| &info.title);
                        text = format!("「{title}」没有关闭 · {text}");
                    }
                    self.error = if text.contains("limit reached") {
                        "终端数量已达上限，请关闭不用的终端后重试。已退出的终端也计入数量。".into()
                    } else {
                        text
                    };
                }
                return;
            }
        };
        match method {
            "terminal/environment" => {
                self.limits = Some(Limits::read(&value));
                if self.creating {
                    self.request(None);
                }
            }
            "terminal/shells" => {
                let shells = value.as_array().into_iter().flatten().map(|shell| Shell {
                    path: s(&shell["path"]).into(),
                    name: s(&shell["name"]).into(),
                });
                self.shells = Some(shells.collect());
            }
            // The user can have turned to another one by now.
            "terminal/create" => {
                self.creating = false;
                if self.turned == Turned::Next || self.active.is_none() {
                    self.attach(s(&value["id"]).into(), cx);
                }
            }
            // Another tab may be open by now. It must not be handed back.
            "terminal/handBack" if self.shows(&id) => match s(&value) {
                "needs-confirmation" => self.confirming = Some(id),
                "unavailable" => self.error = "这个终端已无法交还给 Agent。".into(),
                _ => (),
            },
            _ => (),
        }
    }
    fn create(&mut self, path: Option<String>, w: &mut Window, cx: &mut Context<Self>) {
        w.focus(&self.focus, cx);
        self.start(path, cx);
        if self.creating {
            self.turned = Turned::Next;
        }
    }
    fn start(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        self.choosing = false;
        if self.link.is_none() || self.creating || self.lost {
            return;
        }
        self.creating = true;
        self.error.clear();
        self.request(path);
        cx.notify();
    }
    /// The first one can be asked for before the limits are known. It is
    /// requested when they arrive.
    fn request(&self, path: Option<String>) {
        let Some((link, limits)) = self.link.as_ref().zip(self.limits) else {
            return;
        };
        let (cols, rows) = self.grid().unwrap_or((80, 24));
        let (cols, rows) = limits.size(cols, rows);
        let mut request = json!({"id":uuid::Uuid::new_v4().to_string(),"cols":cols,"rows":rows});
        if let Some(path) = path {
            request["shellPath"] = json!(path);
        }
        let args = json!({"agentId":self.session,"request":request});
        link.call("terminal/create", args);
    }
    fn close(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(link) = &self.link {
            link.call("terminal/close", json!({"agentId":self.session,"id":id}));
        }
        cx.notify();
    }
    fn rename(&mut self, cx: &mut Context<Self>) {
        let title = self.title.read(cx).value().trim().to_owned();
        if let (Some(link), Some(screen)) = (&self.link, &self.active)
            && !title.is_empty()
            && title.chars().count() <= 120
        {
            let args = json!({"agentId":self.session,"id":screen.info.id,"title":title});
            link.call("terminal/rename", args);
        }
        self.renaming = false;
        cx.notify();
    }
    fn shows(&self, id: &str) -> bool {
        self.active
            .as_ref()
            .is_some_and(|screen| screen.info.id == id)
    }
    /// A click on the button of one terminal. Another one can be open by now.
    fn hand_back(&mut self, id: &str, confirmed: bool, cx: &mut Context<Self>) {
        if !self.shows(id) {
            return;
        }
        self.confirming = None;
        self.handing = Some(confirmed);
        // What the input method still writes here would take it back.
        self.marked.clear();
        if let Some(composition) = &mut self.composition
            && composition.terminal == id
        {
            composition.terminal.clear();
        }
        self.hand_over();
        cx.notify();
    }
    /// The Harness takes requests and input on two ways. Typed input that
    /// comes after the hand-back would take the terminal back.
    fn hand_over(&mut self) {
        let Some((link, screen)) = self.link.as_ref().zip(self.active.as_ref()) else {
            return;
        };
        // Another window has the input by now.
        if !screen.writable {
            self.handing = None;
        }
        if screen.settled()
            && let Some(confirmed) = self.handing.take()
        {
            let id = &screen.info.id;
            let args = json!({"agentId":self.session,"id":id,"confirmed":confirmed});
            link.call("terminal/handBack", args);
        }
    }
    /// Columns and rows that fit the panel.
    fn grid(&self) -> Option<(usize, usize)> {
        let metrics = self.metrics.get();
        if metrics.cell <= 0. {
            return None;
        }
        let width = f32::from(metrics.bounds.size.width) - 2. * PADDING;
        let height = f32::from(metrics.bounds.size.height) - 2. * PADDING;
        Some(((width / metrics.cell) as usize, (height / HEIGHT) as usize))
    }
    fn fit(&mut self) {
        if let Some((columns, rows)) = self.grid()
            && let Some(screen) = &mut self.active
            && let Some(link) = &self.link
        {
            let items = screen.resize(columns, rows);
            link.items(&format!("attach-{}", self.attachment), items);
        }
    }
    /// Input of the user, who keeps the terminal by going on.
    fn send(&mut self, cx: &mut Context<Self>, act: impl FnOnce(&mut Screen) -> Vec<Value>) {
        if !self.meant() {
            return;
        }
        self.handing = None;
        self.pass(cx, act);
    }
    fn pass(&mut self, cx: &mut Context<Self>, act: impl FnOnce(&mut Screen) -> Vec<Value>) {
        let stream = self.stream();
        if let (Some(link), Some(screen)) = (&self.link, &mut self.active) {
            link.items(&stream, act(screen));
        }
        cx.notify();
    }
    /// Cell under the pointer, and whether its right half was hit.
    fn cell(&self, position: Point<Pixels>) -> (usize, usize, bool) {
        let metrics = self.metrics.get();
        let local = position - metrics.bounds.origin;
        let x = ((f32::from(local.x) - PADDING) / metrics.cell.max(1.)).max(0.);
        let y = ((f32::from(local.y) - PADDING) / HEIGHT).max(0.);
        let (columns, rows) = self.active.as_ref().map_or((2, 1), Screen::size);
        let past = x as usize >= columns;
        (
            (x as usize).min(columns - 1),
            (y as usize).min(rows - 1),
            past || x.fract() > 0.5,
        )
    }
    fn press(&mut self, event: &MouseDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.active.as_ref().map(|screen| screen.info.id.clone()) {
            self.turn_to(&id, w, cx);
        }
        let (column, row, right) = self.cell(event.position);
        let reports = |screen: &Screen| {
            screen.mode().intersects(TermMode::MOUSE_MODE) && !event.modifiers.shift
        };
        if self.active.as_ref().is_some_and(reports) {
            self.send(cx, |screen| {
                let report = mouse(screen.mode(), 0, column, row, true);
                screen.write(report)
            });
            return;
        }
        if let Some(screen) = &mut self.active {
            screen.select(column, row, right, event.click_count);
            self.dragging = true;
        }
        cx.notify();
    }
    fn release(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        let reports = |screen: &Screen| screen.mode().intersects(TermMode::MOUSE_MODE);
        if std::mem::take(&mut self.dragging) || !self.active.as_ref().is_some_and(reports) {
            return;
        }
        let (column, row, _) = self.cell(event.position);
        self.send(cx, |screen| {
            let report = mouse(screen.mode(), 0, column, row, false);
            screen.write(report)
        });
    }
    fn drag(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if !self.dragging || event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let (column, row, right) = self.cell(event.position);
        if let Some(screen) = &mut self.active {
            screen.extend(column, row, right);
            cx.notify();
        }
    }
    fn scrolled(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        self.wheel += f32::from(event.delta.pixel_delta(px(HEIGHT)).y) / HEIGHT;
        let lines = self.wheel.trunc();
        self.wheel -= lines;
        if lines != 0. {
            let (column, row, _) = self.cell(event.position);
            self.pass(cx, |screen| screen.wheel(lines as i32, column, row));
        }
        cx.stop_propagation();
    }
    fn key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        let stroke = &event.keystroke;
        // While composing, keys belong to the input method.
        if self.composes() {
            return;
        }
        // The user goes on, so nothing is late any more.
        self.composition = None;
        if stroke.modifiers.platform {
            return;
        }
        let held = Held {
            control: stroke.modifiers.control,
            alt: stroke.modifiers.alt,
            shift: stroke.modifiers.shift,
        };
        let mode = self.active.as_ref().map(Screen::mode).unwrap_or_default();
        if let Some(text) = encode(&stroke.key, held, mode) {
            self.send(cx, |screen| screen.write(text));
            cx.stop_propagation();
        }
    }
    /// Whether the input method is writing, for this terminal or another one.
    fn composes(&self) -> bool {
        let composition = self.composition.as_ref();
        composition.is_some_and(|composition| composition.over.is_none())
    }
    /// The input method stops, and nothing was committed.
    fn break_off(&mut self, cx: &mut Context<Self>) {
        self.marked.clear();
        if let Some(composition) = &mut self.composition {
            composition.over = Some(cx.background_executor().now());
        }
        cx.notify();
    }
    fn copy(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.active.as_mut().and_then(Screen::selected) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }
    fn paste(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.send(cx, |screen| screen.paste(&text));
        }
    }
    fn tabs(&self, cx: &mut Context<Self>) -> Div {
        let active = self.active.as_ref().map(|screen| screen.info.id.as_str());
        let several = self.shells.as_ref().is_some_and(|shells| shells.len() > 1);
        row()
            .h(px(40.))
            .flex_shrink_0()
            .px_2()
            .gap_1()
            .border_b_1()
            .border_color(rgb(LINE_COLOR))
            .child(
                row()
                    .id("terminal-tabs")
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .overflow_x_scroll()
                    .children(self.roster.iter().map(|info| {
                        let (show, close) = (info.id.clone(), info.id.clone());
                        let current = active == Some(info.id.as_str());
                        row()
                            .id(SharedString::from(format!("terminal-{}", info.id)))
                            .mark(format!("terminal-{}", info.id))
                            .h(px(28.))
                            .max_w(px(160.))
                            .flex_shrink_0()
                            .pl_2()
                            .gap_1()
                            .rounded_md()
                            .cursor_pointer()
                            .text_size(px(12.))
                            .when(current, |x| x.bg(rgb(TINT)))
                            .hover(|x| x.bg(rgb(TINT)))
                            .child(
                                icon(if info.by_agent {
                                    "bot"
                                } else {
                                    "square-terminal"
                                })
                                .size(px(13.))
                                .text_color(rgb(if info.running { INK } else { MUTED })),
                            )
                            .child(div().min_w_0().truncate().child(info.title.clone()))
                            .child(
                                button("close-terminal", "close", "")
                                    .mark(format!("close-{}", info.id))
                                    .size(px(22.))
                                    .px_0()
                                    .on_click(cx.listener(
                                        move |this, event: &ClickEvent, _, cx| {
                                            cx.stop_propagation();
                                            // By the second click, the next tab is there.
                                            if event.click_count() < 2 {
                                                this.close(&close, cx);
                                            }
                                        },
                                    )),
                            )
                            .on_click(cx.listener(move |this, event: &ClickEvent, w, cx| {
                                let open = this.shows(&show);
                                this.turn_to(&show, w, cx);
                                if open && event.click_count() == 2 {
                                    this.edit_title(w, cx);
                                }
                            }))
                    })),
            )
            .child(
                button("new-terminal", "plus", "")
                    .mark("new-terminal")
                    .on_click(cx.listener(|this, _, w, cx| this.create(None, w, cx))),
            )
            .when(several, |x| {
                x.child(
                    button("choose-shell", "chevron-down", "")
                        .w(px(24.))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.choosing = !this.choosing;
                            cx.notify();
                        })),
                )
            })
    }
    fn edit_title(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(title) = self.active.as_ref().map(|s| s.info.title.clone()) else {
            return;
        };
        self.renaming = true;
        self.title.update(cx, |input, cx| {
            input.set_value(title, w, cx);
            input.focus(w, cx);
            input.select_all(w, cx);
        });
        cx.notify();
    }
    /// One line about the state of the visible terminal, with its action.
    fn notice(&self, cx: &mut Context<Self>) -> Option<Div> {
        let line = |text: String| {
            row()
                .flex_shrink_0()
                .min_h(px(32.))
                .px_3()
                .bg(rgb(PAPER))
                .text_size(px(12.))
                .child(div().flex_1().min_w_0().child(text))
        };
        if self.lost || !self.error.is_empty() {
            return Some(
                line(self.error.clone()).text_color(rgb(RED)).child(
                    button("reattach", "refresh", "重新连接")
                        .text_xs()
                        .on_click(cx.listener(|this, _, _, cx| {
                            if this.lost {
                                let (url, session) = (this.url.clone(), this.session.clone());
                                this.follow(&url, &session, cx);
                            } else {
                                this.error.clear();
                                this.attach_again();
                                cx.notify();
                            }
                        })),
                ),
            );
        }
        let screen = self.active.as_ref()?;
        let info = &screen.info;
        let id = info.id.clone();
        let keep = |cx: &mut Context<Self>| {
            button("keep-control", "x", "取消")
                .mark("keep-control")
                .text_xs()
                .on_click(cx.listener(|this, _, _, cx| {
                    (this.confirming, this.handing) = (None, None);
                    cx.notify();
                }))
        };
        if self.confirming.as_ref() == Some(&id) {
            return Some(
                line("终端里可能有程序正在运行。交还后，Agent 的输入会直接发给它。".into())
                    .child(keep(cx))
                    .child(
                        button("confirm-hand-back", "check", "交还")
                            .mark("confirm-hand-back")
                            .text_xs()
                            .on_click(once(
                                cx.listener(move |this, _, _, cx| this.hand_back(&id, true, cx)),
                            )),
                    ),
            );
        }
        if !info.running {
            return Some(line(match (info.exit, info.error.is_empty()) {
                (_, false) => format!("终端错误：{}", info.error),
                (Some(code), _) => format!("进程已退出（{code}）"),
                _ => "进程已退出".into(),
            }));
        }
        if !screen.connected {
            return Some(line("正在连接…".into()));
        }
        if !screen.takes_input() {
            let text = "Harness 设置的输入上限太小，这里只能查看。";
            return Some(line(text.into()).mark("no-room"));
        }
        if !screen.writable {
            return Some(
                line("输入由另一个窗口控制。".into()).child(
                    button("take-control", "keyboard", "接管输入")
                        .mark("take-control")
                        .text_xs()
                        .on_click(cx.listener(move |this, _, w, cx| {
                            if this.shows(&id) {
                                this.turn_to(&id, w, cx);
                                this.attach_again();
                                cx.notify();
                            }
                        })),
                ),
            );
        }
        if info.by_agent {
            let sandbox = match info.sandbox.as_str() {
                "read-only" => " · 只读沙箱",
                "workspace-write" => " · 工作区沙箱",
                _ => "",
            };
            if info.agent_controls {
                let text = format!("由 Agent 控制{sandbox}。你一输入就由你接管。");
                return Some(line(text));
            }
            if self.handing.is_some() {
                let text = "还有输入没有送达，送达后交还给 Agent。继续输入则不交还。";
                return Some(line(text.into()).child(keep(cx)));
            }
            return Some(
                line(format!("由你控制{sandbox}")).when(!info.released, |x| {
                    x.child(
                        button("hand-back", "bot", "交还给 Agent")
                            .mark("hand-back")
                            .text_xs()
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.hand_back(&id, false, cx)),
                            ),
                    )
                }),
            );
        }
        None
    }
    fn canvas(&self, focused: bool, cx: &mut Context<Self>) -> Div {
        let rows = self.active.as_ref().map(Screen::rows).unwrap_or_default();
        let live = self
            .active
            .as_ref()
            .is_some_and(|screen| screen.info.running && screen.connected);
        let cursor = self
            .active
            .as_ref()
            .and_then(Screen::cursor)
            .filter(|_| live);
        let marked = self.marked.clone();
        let family = chat::mono(cx);
        let metrics = self.metrics.clone();
        let view = cx.entity();
        let focus = self.focus.clone();
        div().size_full().child(
            canvas(
                move |bounds, w, cx| {
                    let font = font(family);
                    let id = w.text_system().resolve_font(&font);
                    let advance = w.text_system().advance(id, px(SIZE), 'm');
                    let cell = advance.map_or(8., |size| f32::from(size.width));
                    let next = Metrics { bounds, cell };
                    let old = metrics.replace(next);
                    if old.bounds.size != bounds.size || old.cell != cell {
                        let view = view.clone();
                        cx.defer(move |cx| view.update(cx, |this, _| this.fit()));
                    }
                    (font, cell, view)
                },
                move |bounds, (font, cell, view), w, cx| {
                    let handler = ElementInputHandler::new(bounds, view);
                    w.handle_input(&focus, handler, cx);
                    let origin = bounds.origin + point(px(PADDING), px(PADDING));
                    paint(&rows, cursor, &marked, focused, &font, cell, origin, w, cx);
                },
            )
            .size_full(),
        )
    }
}

#[allow(clippy::too_many_arguments)]
fn paint(
    rows: &[Vec<Run>],
    cursor: Option<Cursor>,
    marked: &str,
    focused: bool,
    font: &Font,
    cell: f32,
    origin: Point<Pixels>,
    w: &mut Window,
    cx: &mut App,
) {
    let place = |column: usize, row: usize| {
        origin + point(px(column as f32 * cell), px(row as f32 * HEIGHT))
    };
    let area = |column: usize, row: usize, columns: usize| Bounds {
        origin: place(column, row),
        size: size(px(columns as f32 * cell), px(HEIGHT)),
    };
    for (y, runs) in rows.iter().enumerate() {
        for run in runs {
            if let Some(back) = run.ink.back {
                w.paint_quad(gpui::fill(area(run.column, y, run.columns), rgb(back)));
            }
        }
    }
    let block = cursor.filter(|cursor| focused && cursor.shape == CursorShape::Block);
    if let Some(cursor) = cursor {
        let columns = if cursor.wide { 2 } else { 1 };
        let full = area(cursor.column, cursor.row, columns);
        let color = rgb(FOREGROUND);
        match cursor.shape {
            _ if !focused => w.paint_quad(outline(full, color, BorderStyle::Solid)),
            CursorShape::Beam => {
                let size = size(px(1.5), full.size.height);
                w.paint_quad(gpui::fill(Bounds { size, ..full }, color));
            }
            CursorShape::Underline => {
                let line = Bounds {
                    origin: full.origin + point(px(0.), full.size.height - px(2.)),
                    size: size(full.size.width, px(2.)),
                };
                w.paint_quad(gpui::fill(line, color));
            }
            _ => w.paint_quad(gpui::fill(full, color)),
        }
    }
    let mut text = |text: &str, column: usize, y: usize, run: &Run, color: u32| {
        let mut font = font.clone();
        if run.ink.bold {
            font.weight = FontWeight::BOLD;
        }
        if run.ink.italic {
            font.style = FontStyle::Italic;
        }
        let style = TextRun {
            len: text.len(),
            font,
            color: rgb(color).into(),
            background_color: None,
            underline: run.ink.underline.then(|| UnderlineStyle {
                thickness: px(1.),
                ..UnderlineStyle::default()
            }),
            strikethrough: run.strike.then(|| StrikethroughStyle {
                thickness: px(1.),
                color: None,
            }),
        };
        // Fallback fonts have other widths. Pin each glyph to its cell.
        let width = px(cell * if run.wide { 2. } else { 1. });
        let line =
            w.text_system()
                .shape_line(text.to_owned().into(), px(SIZE), &[style], Some(width));
        let _ = line.paint(place(column, y), px(HEIGHT), TextAlign::Left, None, w, cx);
    };
    for (y, runs) in rows.iter().enumerate() {
        for run in runs {
            let color = run.ink.color.unwrap_or(FOREGROUND);
            if !run.text.trim().is_empty() {
                text(&run.text, run.column, y, run, color);
            }
            // The glyph below a solid cursor changes to the background color.
            if let Some(cursor) = block.filter(|cursor| {
                cursor.row == y && (run.column..run.column + run.columns).contains(&cursor.column)
            }) {
                let glyph = if run.wide || !run.text.is_ascii() {
                    run.text.as_str()
                } else {
                    let at = cursor.column - run.column;
                    &run.text[at..at + 1]
                };
                text(glyph, cursor.column, y, run, BACKGROUND);
            }
        }
    }
    if let Some(cursor) = cursor.filter(|_| !marked.is_empty()) {
        let columns = marked
            .chars()
            .map(|c| if c.is_ascii() { 1 } else { 2 })
            .sum::<usize>();
        let back = area(cursor.column, cursor.row, columns);
        w.paint_quad(gpui::fill(back, rgb(BACKGROUND)));
        let style = TextRun {
            len: marked.len(),
            font: font.clone(),
            color: rgb(FOREGROUND).into(),
            background_color: None,
            underline: Some(UnderlineStyle {
                thickness: px(1.),
                ..UnderlineStyle::default()
            }),
            strikethrough: None,
        };
        let line = w
            .text_system()
            .shape_line(marked.to_owned().into(), px(SIZE), &[style], None);
        let start = place(cursor.column, cursor.row);
        let _ = line.paint(start, px(HEIGHT), TextAlign::Left, None, w, cx);
    }
}

impl EntityInputHandler for Shells {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let units: Vec<u16> = self.marked.encode_utf16().collect();
        Some(String::from_utf16_lossy(units.get(range)?))
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let end = self.marked.encode_utf16().count();
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }
    /// Also while it writes for another terminal. Linux only tells that it
    /// stopped if something is marked.
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.composes()
            .then(|| 0..self.marked.encode_utf16().count())
    }
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.break_off(cx);
    }
    fn replace_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked.clear();
        cx.notify();
        let now = cx.background_executor().now();
        let begun = self.composition.take().filter(|composition| {
            let over = composition.over;
            over.is_none_or(|over| now.duration_since(over) < LATE)
        });
        if begun.is_some_and(|begun| !self.shows(&begun.terminal)) {
            return;
        }
        let text = text.replace('\n', "\r");
        self.send(cx, |screen| screen.write(text));
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if text.is_empty() {
            return self.break_off(cx);
        }
        if !self.meant() {
            return;
        }
        let Some(open) = self.active.as_ref().map(|screen| &screen.info.id) else {
            return;
        };
        if !self.composes() {
            // The user goes on.
            self.handing = None;
            self.composition = Some(Composition {
                terminal: open.clone(),
                over: None,
            });
        }
        let begun = self.composition.as_ref();
        if begun.is_some_and(|begun| begun.terminal == *open) {
            self.marked = text.into();
            cx.notify();
        }
    }
    /// Where the input method opens its list.
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let cursor = self.active.as_ref()?.cursor()?;
        let cell = self.metrics.get().cell;
        Some(Bounds {
            origin: bounds.origin
                + point(
                    px(PADDING + cursor.column as f32 * cell),
                    px(PADDING + cursor.row as f32 * HEIGHT),
                ),
            size: size(px(cell), px(HEIGHT)),
        })
    }
    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Render for Shells {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // It gets nothing until the user turns to it, and looks like that.
        let other = self.active.is_some() && self.turned != Turned::Next && !self.meant();
        if other && self.focus.is_focused(w) {
            w.blur(cx);
        }
        let focused = self.meant() && self.focus.is_focused(w) && w.is_window_active();
        let empty = self.active.is_none();
        let open = self.active.as_ref().map(|screen| screen.info.id.clone());
        let open = SharedString::from(open.unwrap_or_default());
        let (shown, scrolled) = (open.clone(), open.clone());
        col()
            .size_full()
            .bg(rgb(BACKGROUND))
            .child(self.tabs(cx))
            .when(self.choosing, |x| {
                let shells = self.shells.iter().flatten().enumerate();
                x.child(
                    col()
                        .p_2()
                        .border_b_1()
                        .border_color(rgb(LINE_COLOR))
                        .child(small("选择 Shell").px_2())
                        .children(shells.map(|(i, shell)| {
                            let path = shell.path.clone();
                            row()
                                .id(("shell", i))
                                .h(px(30.))
                                .px_2()
                                .rounded_md()
                                .cursor_pointer()
                                .text_size(px(13.))
                                .hover(|x| x.bg(rgb(TINT)))
                                .child(shell.name.clone())
                                .child(small(shell.path.clone()))
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    this.create(Some(path.clone()), w, cx);
                                }))
                        })),
                )
            })
            .when(self.renaming, |x| {
                x.child(
                    row()
                        .p_2()
                        .child(div().flex_1().child(Input::new(&self.title).h(px(28.))))
                        .child(
                            button("save-title", "check", "")
                                .on_click(cx.listener(|this, _, _, cx| this.rename(cx))),
                        ),
                )
            })
            // A press on a button for one terminal is no click for the next.
            .children(self.notice(cx).map(|line| line.id(open)))
            .child(if empty {
                col()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_3()
                    .child(small(if self.creating {
                        "正在启动…"
                    } else if self.link.is_none() {
                        "请先选择会话"
                    } else {
                        "在会话工作区运行命令"
                    }))
                    .when(!self.creating && self.link.is_some(), |x| {
                        x.child(
                            button("first-terminal", "square-terminal", "新建终端")
                                .border_1()
                                .border_color(rgb(LINE_COLOR))
                                .on_click(cx.listener(|this, _, w, cx| this.create(None, w, cx))),
                        )
                    })
                    .into_any_element()
            } else {
                div()
                    .id("terminal-screen")
                    .mark("terminal-screen")
                    .key_context("Terminal")
                    .track_focus(&self.focus)
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_hidden()
                    .cursor_text()
                    .on_key_down(cx.listener(|this, event, _, cx| this.key(event, cx)))
                    .on_action(cx.listener(|this, _: &Tab, _, cx| {
                        this.send(cx, |screen| screen.write("\t".into()));
                    }))
                    .on_action(cx.listener(|this, _: &BackTab, _, cx| {
                        this.send(cx, |screen| screen.write("\u{1b}[Z".into()));
                    }))
                    .on_action(cx.listener(|this, _: &Copy, _, cx| this.copy(cx)))
                    .on_action(cx.listener(|this, _: &Paste, _, cx| this.paste(cx)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event, w, cx| {
                            // Another one can be open by now.
                            if this.shows(&shown) {
                                this.press(event, w, cx);
                            }
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, event, _, cx| this.release(event, cx)),
                    )
                    .on_mouse_move(cx.listener(|this, event, _, cx| this.drag(event, cx)))
                    .on_scroll(cx.listener(move |this, event, _, cx| {
                        if this.shows(&scrolled) {
                            this.scrolled(event, cx);
                        }
                    }))
                    .child(self.canvas(focused, cx))
                    .into_any_element()
            })
    }
}

/// For src/screens.rs, which does not run on Windows.
#[cfg(all(test, not(windows)))]
impl Shells {
    pub fn screen_text(&self) -> String {
        self.active.as_ref().map(Screen::text).unwrap_or_default()
    }
    pub fn linked(&self) -> bool {
        self.link.is_some()
    }
    pub fn ready(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|s| s.connected && s.writable)
    }
    pub fn close_all(&mut self, cx: &mut Context<Self>) {
        for info in self.roster.clone() {
            self.close(&info.id, cx);
        }
    }
    pub fn count(&self) -> usize {
        self.roster.len()
    }
    pub fn columns(&self) -> usize {
        self.active.as_ref().map_or(0, |screen| screen.size().0)
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use super::{LATE, Limits, Link, Shells, Signal};
    use crate::screens::Stage;
    use gpui::{
        ClipboardItem, Context, Entity, EntityInputHandler, Focusable, PlatformInput, ScrollDelta,
        ScrollEvent, Window, point,
    };
    use serde_json::{Value, json};

    /// What the key sends.
    const UP: &str = "\u{1b}[A";

    /// Terminals of a session, and what is sent to them.
    struct Desk<F> {
        stage: Stage,
        shells: Entity<Shells>,
        given: F,
    }
    fn desk() -> Desk<impl Fn() -> Vec<(String, Value)>> {
        let (mut stage, _jobs) = Stage::alone();
        let (link, given) = Link::idle();
        let shells = stage.act(|app, w, cx| {
            // Without this, the focus does not count.
            w.activate_window();
            (app.inspector, app.terminal) = (true, true);
            app.url = "http://127.0.0.1:1".into();
            app.shells.update(cx, |shells, _| {
                (shells.session, shells.url) = ("test".into(), app.url.clone());
                shells.link = Some(link);
                shells.limits = Some(Limits::read(&Value::Null));
            });
            app.shells.clone()
        });
        Desk {
            stage,
            shells,
            given,
        }
    }
    impl<F: Fn() -> Vec<(String, Value)>> Desk<F> {
        fn act<T>(
            &mut self,
            act: impl FnOnce(&mut Shells, &mut Window, &mut Context<Shells>) -> T,
        ) -> T {
            let shells = self.shells.clone();
            let done = self
                .stage
                .act(|_, w, cx| shells.update(cx, |shells, cx| act(shells, w, cx)));
            self.stage.shows("");
            done
        }
        /// Open a tab, as a click on it does.
        fn open(&mut self, id: &str) {
            self.act(|shells, w, cx| shells.turn_to(id, w, cx));
            self.attached(id);
        }
        /// Each was begun by an Agent, and takes little at a time.
        fn attached(&mut self, id: &str) {
            let info = json!({"id":id,"title":id,"state":"running","cols":80,"rows":24,
                "origin":"agent","control":"user"});
            let window = json!({"maxBytes":4096,"frameOverheadBytes":46});
            self.frame(
                json!({"type":"snapshot","writable":true,"screen":"","info":info,
                "inputWindow":window}),
            );
        }
        fn frame(&mut self, frame: Value) {
            self.act(|shells, _, cx| {
                shells.signal(Signal::Item(shells.stream(), frame), cx);
            });
        }
        /// The Harness takes one frame after the other. Returns how much was
        /// typed, and the hand-backs, in order.
        fn drain(&mut self) -> Vec<String> {
            let (mut all, mut typed) = (Vec::new(), 0);
            let mut waiting = std::collections::VecDeque::new();
            loop {
                for (name, value) in (self.given)() {
                    if value["typed"] == true {
                        typed += value["data"].as_str().unwrap().len();
                    }
                    waiting.extend(value["sequence"].as_u64());
                    if name == "terminal/handBack" {
                        assert!(waiting.is_empty(), "this would take it back");
                        all.extend([typed.to_string(), value["confirmed"].to_string()]);
                    }
                }
                let Some(sequence) = waiting.pop_front() else {
                    return all;
                };
                self.frame(json!({"type":"ack","sequence":sequence}));
            }
        }
        /// What was typed into the open terminal. Nothing may go elsewhere.
        fn typed(&mut self) -> String {
            let open = self.act(|shells, _, _| shells.stream());
            let given = (self.given)().into_iter();
            let typed = given.filter(|(_, item)| item["typed"] == true);
            let typed = typed.map(|(stream, item)| {
                assert_eq!(stream, open);
                item["data"].as_str().unwrap().to_owned()
            });
            typed.collect()
        }
        /// What the system calls while the input method writes.
        fn compose(&mut self, text: &str) -> String {
            self.act(|shells, w, cx| {
                shells.replace_and_mark_text_in_range(None, text, None, w, cx);
                shells.marked.clone()
            })
        }
        fn commit(&mut self, text: &str) -> String {
            self.act(|shells, w, cx| shells.replace_text_in_range(None, text, w, cx));
            assert!(!self.composing());
            self.typed()
        }
        /// Linux only says that it ended if something is marked.
        fn composing(&mut self) -> bool {
            self.act(|shells, w, cx| {
                let composing = shells.marked_text_range(w, cx).is_some();
                assert!(composing || shells.marked.is_empty(), "it is still shown");
                composing
            })
        }
        /// The terminals of the session are these by now.
        fn listed(&mut self, ids: &[&str]) {
            let tabs = ids.iter().map(|id| json!({"id":id,"title":id}));
            let roster = Signal::Item("roster".into(), tabs.collect());
            self.act(|shells, _, cx| shells.signal(roster, cx));
        }
        /// Another window has the input of this one.
        fn watched(&mut self, id: &str) {
            let info = json!({"id":id,"title":id,"state":"running"});
            self.frame(json!({"type":"state","writable":false,"info":info}));
        }
        fn created(&mut self, result: anyhow::Result<Value>) {
            let reply = Signal::Reply("terminal/create", String::new(), result);
            self.act(|shells, _, cx| shells.signal(reply, cx));
        }
        /// The panel lost its connection, or shows another session.
        fn connect(&mut self, other: bool) {
            self.act(|shells, _, cx| {
                shells.lost = true;
                let link = shells.link.take();
                let session = if other { "other" } else { "test" };
                shells.follow("", session, cx);
                // The test still follows the session of the window.
                shells.session = "test".into();
                shells.url = "http://127.0.0.1:1".into();
                shells.link = link;
                shells.limits = Some(Limits::read(&Value::Null));
            });
        }
        /// The user types on, without a click.
        fn goes_on(&mut self) -> String {
            self.stage.key("up");
            self.typed()
        }
        fn key(&mut self, key: &'static str) -> String {
            self.act(|shells, w, cx| w.focus(&shells.focus, cx));
            self.stage.key(key);
            self.typed()
        }
    }

    /// The input method does not know about terminals. What was begun in one
    /// must not reach another.
    #[test]
    fn a_composition_stays_with_its_terminal() {
        // It goes on after the change, and is committed.
        let mut desk = desk();
        desk.open("a");
        assert_eq!(desk.compose("ni"), "ni");
        desk.open("b");
        assert_eq!(desk.compose("nihao"), "", "it is not written here");
        assert!(desk.composing());
        assert_eq!(desk.key("up"), "", "the key is for the input method");
        assert_eq!(desk.commit("你好"), "");
        assert_eq!(desk.key("up"), "\u{1b}[A");
        // What is begun here is written here.
        assert_eq!(desk.compose("hao"), "hao");
        assert_eq!(desk.commit("好"), "好");
        // It was not for this one, so it goes on when the user is back.
        desk.compose("ni");
        desk.open("a");
        assert_eq!(desk.compose("nih"), "");
        desk.open("b");
        assert_eq!(desk.compose("nihao"), "nihao");
        assert_eq!(desk.commit("你好"), "你好");
        // Each system has its own way to say that nothing comes of it.
        for end in 0..3 {
            desk.open("a");
            desk.compose("ni");
            desk.open("b");
            desk.act(|shells, w, cx| match end {
                0 => shells.replace_and_mark_text_in_range(None, "", None, w, cx),
                1 => shells.replace_text_in_range(Some(0..0), "", w, cx),
                _ => shells.unmark_text(w, cx),
            });
            assert!(!desk.composing());
            assert_eq!(desk.compose("hao"), "hao", "{end}");
            assert_eq!(desk.commit("好"), "好", "{end}");
        }
        // Another terminal can be handed back in between.
        desk.open("a");
        desk.compose("ni");
        desk.open("b");
        desk.drain();
        desk.stage.click("hand-back");
        assert_eq!(desk.drain(), ["0", "false"]);
        desk.open("a");
        assert_eq!(desk.commit("你"), "你");
    }

    /// Input that arrives after the hand-back takes the terminal back.
    #[test]
    fn a_terminal_is_handed_back_once_it_has_all_input() {
        let text = "x".repeat(9000);
        let state = |control: &str, writable: bool| {
            let info = json!({"id":"a","state":"running","origin":"agent","control":control});
            json!({"type":"state","writable":writable,"info":info})
        };
        let mut desk = desk();
        for next in [
            "nothing",
            "scrolling",
            "confirmed",
            "typing",
            "pasting",
            "a word",
            "half a word",
            "half a word, broken off",
            "cancel",
            "another tab",
            "another window",
            "a new connection",
            "another session",
        ] {
            desk.open("a");
            desk.drain();
            desk.act(|shells, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                shells.paste(cx);
            });
            let half = next.starts_with("half");
            if half {
                assert_eq!(desk.compose("ni"), "ni");
            }
            if next == "confirmed" {
                desk.act(|shells, _, _| shells.confirming = Some("a".into()));
                desk.stage.click("confirm-hand-back");
            } else {
                desk.stage.click("hand-back");
            }
            assert!(desk.stage.shows("keep-control") && !desk.stage.shows("hand-back"));
            let mut expected = vec!["9000", "false"];
            match next {
                "nothing" => (),
                _ if half => (),
                "confirmed" => expected[1] = "true",
                "scrolling" => desk.act(|shells, _, cx| {
                    let delta = ScrollDelta::Lines(point(0., 2.));
                    shells.scrolled(
                        &ScrollEvent {
                            delta,
                            ..ScrollEvent::default()
                        },
                        cx,
                    );
                }),
                _ => expected.clear(),
            }
            match next {
                "typing" => {
                    desk.act(|shells, w, cx| w.focus(&shells.focus, cx));
                    desk.stage.key("up");
                }
                "pasting" => desk.act(|shells, _, cx| shells.paste(cx)),
                "a word" => assert_eq!(desk.compose("ni"), "ni"),
                "cancel" => desk.stage.click("keep-control"),
                "another tab" => {
                    desk.open("b");
                    desk.open("a");
                }
                "another window" => {
                    desk.frame(state("user", false));
                    desk.frame(state("user", true));
                }
                "a new connection" => {
                    desk.act(|shells, _, _| shells.attach_again());
                    desk.attached("a");
                }
                "another session" => desk.act(|shells, _, cx| {
                    let link = shells.link.take();
                    shells.follow("", "other", cx);
                    (shells.link, shells.session) = (link, "test".into());
                    shells.limits = Some(Limits::read(&Value::Null));
                }),
                _ => (),
            }
            if next == "another session" {
                desk.open("a");
            }
            assert_eq!(desk.drain(), expected, "{next}");
            if next == "a word" {
                assert_eq!(desk.commit("你"), "你");
            }
            if half {
                // It was begun before, so it does not take the terminal back.
                assert!(desk.act(|shells, _, _| shells.marked.is_empty()));
                if next != "half a word" {
                    desk.act(|shells, w, cx| shells.unmark_text(w, cx));
                }
                assert_eq!(desk.commit("你"), "", "{next}");
            }
            if expected.is_empty() {
                assert!(
                    desk.stage.shows("hand-back"),
                    "{next}: it can be handed back"
                );
            }
        }
        // Someone else hands it back. The rest of the text is given up.
        desk.open("a");
        desk.drain();
        desk.act(|shells, _, cx| shells.paste(cx));
        desk.frame(state("agent", true));
        let told = desk.act(|shells, _, _| shells.error.clone());
        assert!(told.contains("没有发出"), "{told}");
    }

    /// X11 breaks it off with the click on another tab, and may commit it then.
    #[test]
    fn a_late_commit_does_not_reach_the_next_terminal() {
        let mut desk = desk();
        for next in ["nothing", "a key", "a word", "a while", "elsewhere"] {
            desk.open("a");
            desk.act(|shells, w, cx| w.focus(&shells.focus, cx));
            desk.compose("ni");
            if next == "elsewhere" {
                // The input method does not tell that it goes on there.
                desk.stage.act(|app, w, cx| {
                    let composer = app.composer.clone();
                    composer.update(cx, |input, cx| input.focus(w, cx));
                });
                desk.stage.shows("");
            } else {
                desk.act(|shells, w, cx| shells.unmark_text(w, cx));
            }
            assert!(!desk.composing());
            desk.open("b");
            match next {
                "nothing" => assert_eq!(desk.commit("你"), ""),
                "a key" => assert_eq!(desk.key("up"), "\u{1b}[A"),
                "a word" => assert_eq!(desk.compose("hao"), "hao"),
                _ => desk.stage.cx.advance_clock(LATE),
            }
            // By now, it is what the user writes here.
            assert_eq!(desk.commit("好"), "好", "{next}");
        }
        // Before the change, it is not late.
        desk.open("a");
        desk.compose("ni");
        desk.act(|shells, w, cx| shells.unmark_text(w, cx));
        assert_eq!(desk.commit("你"), "你");
    }

    /// The Harness ends a terminal that gets more than it takes.
    #[test]
    fn a_terminal_keeps_to_the_limits_of_the_harness() {
        let (mut stage, _jobs) = Stage::alone();
        let (link, calls) = Link::idle();
        let shells = stage.act(|app, _, _| {
            (app.inspector, app.terminal) = (true, true);
            app.url = "http://127.0.0.1:1".into();
            app.shells.clone()
        });
        let signal = |stage: &mut Stage, signal: Signal| {
            stage.act(|_, _, cx| shells.update(cx, |shells, cx| shells.signal(signal, cx)));
        };
        let open = |stage: &mut Stage, id: &str, room: u64| {
            let info = json!({"id":id,"title":id,"state":"running","cols":80,"rows":24});
            let window = json!({"maxBytes":room,"frameOverheadBytes":46});
            let first = json!({"type":"snapshot","writable":true,"screen":"","info":info,
                "inputWindow":window});
            let stream = stage.act(|_, _, cx| {
                shells.update(cx, |shells, cx| {
                    shells.attach(id.into(), cx);
                    shells.stream()
                })
            });
            signal(stage, Signal::Item(stream, first));
        };
        let longest = |stage: &mut Stage| {
            stage.act(|_, _, cx| {
                shells.update(cx, |shells, _| {
                    let sent = shells.active.as_mut().unwrap().paste(&"x".repeat(9000));
                    sent[0]["data"].as_str().unwrap().len()
                })
            })
        };
        let size = |stage: &mut Stage| {
            assert!(!stage.shows("no-room"));
            stage.act(|_, _, cx| shells.read(cx).active.as_ref().unwrap().size())
        };
        let reply = |method, value| Signal::Reply(method, String::new(), Ok(value));
        stage.act(|_, _, cx| {
            shells.update(cx, |shells, _| {
                (shells.session, shells.url) = ("test".into(), "http://127.0.0.1:1".into());
                shells.link = Some(link);
            });
        });
        // The button is there before the limits are known.
        stage.click("new-terminal");
        stage.click("new-terminal");
        assert!(calls().is_empty());
        let told = json!({"maxInputBytes":100,"maxCols":30,"maxRows":12});
        signal(&mut stage, reply("terminal/environment", told));
        let request = calls();
        assert_eq!(request.len(), 1);
        let (method, args) = &request[0];
        assert_eq!(*method, "terminal/create");
        assert_eq!(args["request"]["cols"], 30);
        assert_eq!(args["request"]["rows"], 12);
        signal(&mut stage, reply("terminal/create", json!({"id":"a"})));
        open(&mut stage, "a", 1 << 18);
        assert_eq!(size(&mut stage), (30, 12));
        assert_eq!(longest(&mut stage), 100);
        let usual = json!({"maxInputBytes":65536,"maxCols":500,"maxRows":200});
        signal(&mut stage, reply("terminal/environment", usual));
        let asked = calls().iter().any(|(name, _)| name == "terminal/create");
        assert!(!asked, "nobody asked for another one");
        open(&mut stage, "b", 1 << 18);
        let (columns, rows) = size(&mut stage);
        assert!(columns > 30 && rows > 12, "{columns} {rows}");
        assert_eq!(longest(&mut stage), 8192);
        open(&mut stage, "c", 60);
        assert!(stage.shows("no-room"));
        // Another connection has to tell its own.
        stage.act(|_, _, cx| {
            shells.update(cx, |shells, cx| {
                shells.follow("http://127.0.0.1:1", "other", cx);
                assert!(shells.limits.is_none());
            });
        });
    }

    /// Tabs move when one before them is closed, also while a button is held.
    #[test]
    fn a_press_on_one_tab_does_not_close_the_next() {
        let Desk {
            mut stage,
            shells,
            given,
        } = desk();
        let list = |stage: &mut Stage, ids: &[&str]| {
            let tabs = ids.iter().map(|id| json!({"id":id,"title":"zsh"}));
            let roster = Signal::Item("roster".into(), tabs.collect());
            stage.act(|_, _, cx| {
                shells.update(cx, |shells, cx| {
                    shells.signal(roster, cx);
                    cx.notify();
                });
            });
        };
        let closed = || -> Vec<Value> {
            let sent = given().into_iter();
            let closed = sent.filter(|(name, _)| name == "terminal/close");
            closed.map(|(_, args)| args["id"].clone()).collect()
        };
        list(&mut stage, &["a", "b", "c"]);
        let at = stage.place("close-b").center();
        stage.press_at(at);
        list(&mut stage, &["b", "c"]);
        stage.release_at(at);
        assert_eq!(closed(), [] as [Value; 0]);
        stage.click_at(at);
        assert_eq!(closed(), ["c"]);
        // A double click closes one. The next has moved there by then.
        list(&mut stage, &["a", "b", "c"]);
        let at = stage.place("close-b").center();
        stage.click_at(at);
        list(&mut stage, &["a", "c"]);
        stage.click_again_at(at);
        assert_eq!(closed(), ["b"]);
    }

    /// The user writes in one terminal, and another one takes its place. What
    /// they go on to write is not for that one until they turn to it.
    #[test]
    fn the_next_terminal_has_to_be_selected_again() {
        for way in [
            "closed",
            "connected again",
            "another session",
            "not created",
        ] {
            let mut desk = desk();
            desk.listed(&["a", "b"]);
            desk.attached("b");
            desk.stage.click("terminal-b");
            assert_eq!(desk.goes_on(), UP);
            for ids in [&["a", "b", "c"][..], &["b", "c"]] {
                desk.listed(ids);
                assert_eq!(desk.goes_on(), UP, "it is still open");
            }
            desk.compose("ni");
            let open = match way {
                "not created" => {
                    desk.stage.click("new-terminal");
                    desk.created(Err(anyhow::anyhow!("no shell")));
                    "b"
                }
                _ => {
                    if way != "closed" {
                        desk.connect(way == "another session");
                    }
                    desk.listed(&["c"]);
                    desk.attached("c");
                    "c"
                }
            };
            // The first of it can arrive before the next frame.
            desk.act(|shells, w, cx| {
                shells.replace_text_in_range(None, "x", w, cx);
                cx.write_to_clipboard(ClipboardItem::new_string("y".into()));
                shells.paste(cx);
            });
            assert_eq!(desk.compose("ni"), "");
            assert!(!desk.composing());
            assert_eq!(desk.goes_on(), "", "{way}");
            let focused = desk.act(|shells, w, _| shells.focus.is_focused(w));
            assert!(!focused, "{way}: the cursor tells that it gets nothing");
            desk.stage.click(&format!("terminal-{open}"));
            assert_eq!(desk.goes_on(), UP, "{way}");
        }
        // A click on the picture of one is no click on the next, which can be
        // there before it is drawn. The same holds for the button that takes
        // the input back from another window.
        for name in ["terminal-screen", "take-control"] {
            let mut desk = desk();
            desk.listed(&["a", "b"]);
            desk.attached("b");
            desk.watched("b");
            let count = desk.act(|shells, _, _| shells.attachment);
            let at = desk.stage.place(name).center();
            let roster = Signal::Item("roster".into(), json!([{"id":"c"}]));
            let shells = desk.shells.clone();
            desk.stage.early_click_at(at, |_, _, cx| {
                shells.update(cx, |shells, cx| shells.signal(roster, cx));
            });
            assert_eq!(desk.act(|shells, _, _| shells.attachment), count + 1);
            desk.attached("c");
            assert_eq!(desk.goes_on(), "", "{name}");
            desk.watched("c");
            desk.stage.click(name);
            desk.attached("c");
            assert_eq!(desk.goes_on(), UP, "{name}");
        }
        // The wheel moves like the arrow keys in some programs.
        for replaced in [true, false] {
            let mut desk = desk();
            desk.listed(&["a", "b"]);
            desk.attached("b");
            let wheel = PlatformInput::Scroll(ScrollEvent {
                position: desk.stage.place("terminal-screen").center(),
                delta: ScrollDelta::Lines(point(0., 1.)),
                ..Default::default()
            });
            let shells = desk.shells.clone();
            (desk.given)();
            desk.stage.early([wheel], |_, _, cx| {
                shells.update(cx, |shells, cx| {
                    if replaced {
                        let roster = Signal::Item("roster".into(), json!([{"id":"a"}]));
                        shells.signal(roster, cx);
                    }
                    let info = json!({"id":if replaced { "a" } else { "b" },"state":"running"});
                    let full = json!({"type":"snapshot","writable":true,"info":info,
                        "screen":"\u{1b}[?1049h\u{1b}[?1007h"});
                    shells.signal(Signal::Item(shells.stream(), full), cx);
                });
            });
            let sent = (desk.given)().into_iter();
            let sent = sent.filter(|(_, item)| item["data"] == UP).count();
            assert_eq!(sent, usize::from(!replaced));
        }
        let mut desk = desk();
        // Who writes a message is not disturbed.
        let composer = desk.stage.act(|app, w, cx| {
            let focus = app.composer.focus_handle(cx);
            w.focus(&focus, cx);
            focus
        });
        desk.listed(&["d"]);
        assert!(desk.stage.act(|_, w, _| composer.is_focused(w)));
        // To open the panel is to turn to what it shows.
        desk.listed(&[]);
        desk.stage.act(|app, w, cx| {
            app.toggle_terminal(w, cx);
            app.toggle_terminal(w, cx);
        });
        desk.listed(&["e"]);
        desk.attached("e");
        assert_eq!(desk.goes_on(), UP);
    }

    /// A new terminal takes a moment. What is written until then is for that
    /// one, unless the user turns to another one meanwhile.
    #[test]
    fn a_new_terminal_gets_the_keys_if_the_user_waits_for_it() {
        for next in [
            "nothing",
            "another tab",
            "the same tab",
            "a tab that goes",
            "connected again",
        ] {
            let mut desk = desk();
            desk.listed(&["a", "b"]);
            desk.attached("b");
            desk.stage.click("terminal-b");
            desk.stage.click("new-terminal");
            assert_eq!(desk.goes_on(), "", "it is not for this one");
            let open = match next {
                "another tab" => {
                    desk.stage.click("terminal-a");
                    desk.attached("a");
                    "a"
                }
                "the same tab" => {
                    desk.stage.click("terminal-b");
                    "b"
                }
                "a tab that goes" => {
                    desk.stage.click("terminal-a");
                    desk.listed(&["b"]);
                    desk.created(Ok(json!({"id":"new"})));
                    desk.attached("new");
                    assert!(desk.stage.shows("terminal-screen"));
                    assert_eq!(desk.goes_on(), "");
                    continue;
                }
                "connected again" => {
                    desk.connect(false);
                    desk.listed(&["a", "b", "new"]);
                    desk.attached("b");
                    assert_eq!(desk.goes_on(), "", "nobody knows whether it is there");
                    continue;
                }
                _ => "new",
            };
            let goes_on = desk.goes_on();
            assert_eq!(goes_on.is_empty(), open == "new", "{next}");
            desk.created(Ok(json!({"id":"new"})));
            desk.listed(&["a", "b", "new"]);
            let shown = desk.act(|shells, _, _| shells.active.as_ref().unwrap().info.id.clone());
            assert_eq!(shown, open, "{next}");
            if open == "new" {
                desk.attached("new");
            }
            assert_eq!(desk.goes_on(), UP, "{next}");
        }
    }

    /// A program may run in the terminal that is handed back, so the user
    /// has to confirm it for that one.
    #[test]
    fn only_the_terminal_that_was_asked_for_is_handed_back() {
        let (mut stage, _jobs) = Stage::alone();
        let (link, calls) = Link::idle();
        let shells = stage.act(|app, _, _| {
            (app.inspector, app.terminal) = (true, true);
            app.url = "http://127.0.0.1:1".into();
            app.shells.clone()
        });
        let info = |id: &str| {
            json!({"id":id,"title":id,"state":"running","origin":"agent","control":"user",
                "cols":80,"rows":24})
        };
        let snapshot =
            |id: &str| json!({"type":"snapshot","writable":true,"screen":"","info":info(id)});
        stage.act(|_, _, cx| {
            shells.update(cx, |shells, cx| {
                (shells.session, shells.url) = ("test".into(), "http://127.0.0.1:1".into());
                shells.link = Some(link);
                shells.limits = Some(Limits::read(&Value::Null));
                let opened = |shells: &super::Shells| {
                    let screen = shells.active.as_ref().unwrap();
                    screen.info.id.clone()
                };
                shells.list(&json!([info("b"), info("a")]), cx);
                assert_eq!(opened(shells), "a");
                // The panel returns to the tab that was open.
                shells.attach("b".into(), cx);
                shells.active = None;
                shells.list(&json!([info("b"), info("a")]), cx);
                assert_eq!(opened(shells), "b");
            });
        });
        let show = |stage: &mut Stage, id: &str| {
            stage.act(|_, _, cx| {
                shells.update(cx, |shells, cx| {
                    shells.attach(id.into(), cx);
                    shells.signal(Signal::Item(shells.stream(), snapshot(id)), cx);
                });
            });
        };
        let reply = |stage: &mut Stage, result| {
            let reply = Signal::Reply("terminal/handBack", "a".to_owned(), result);
            stage.act(|_, _, cx| {
                shells.update(cx, |shells, cx| {
                    shells.signal(reply, cx);
                    std::mem::take(&mut shells.error)
                })
            })
        };
        let asks = |stage: &mut Stage| {
            reply(stage, Ok(json!("needs-confirmation")));
            stage.shows("confirm-hand-back")
        };
        // Any tab can be closed, so the message has to name it.
        stage.act(|_, _, cx| {
            shells.update(cx, |shells, cx| {
                let refused = Err(anyhow::anyhow!("refused"));
                shells.signal(Signal::Reply("terminal/close", "b".into(), refused), cx);
                assert!(std::mem::take(&mut shells.error).contains("「b」"));
            });
        });
        let unavailable = || Ok(json!("unavailable"));
        let failed = || Err(anyhow::anyhow!("a is closed"));
        let sent = || -> Vec<(Value, Value)> {
            let calls = calls().into_iter();
            calls
                .filter(|(method, _)| method == "terminal/handBack")
                .map(|(_, args)| (args["id"].clone(), args["confirmed"].clone()))
                .collect()
        };
        show(&mut stage, "a");
        stage.click("hand-back");
        show(&mut stage, "b");
        assert!(!asks(&mut stage), "this is another terminal");
        for result in [unavailable(), failed()] {
            assert_eq!(reply(&mut stage, result), "", "and so is its problem");
        }
        show(&mut stage, "a");
        for result in [unavailable(), failed()] {
            assert_ne!(reply(&mut stage, result), "");
        }
        assert!(asks(&mut stage));
        // The warning comes up under the pointer.
        stage.click_again("confirm-hand-back");
        stage.click("confirm-hand-back");
        assert_eq!(
            sent(),
            [(json!("a"), json!(false)), (json!("a"), json!(true))]
        );
        // It can be closed while the button is held, and another one opens.
        show(&mut stage, "a");
        let at = stage.place("hand-back").center();
        stage.press_at(at);
        show(&mut stage, "b");
        stage.release_at(at);
        // The next frame is not always drawn by then.
        stage.act(|_, _, cx| shells.update(cx, |shells, cx| shells.hand_back("a", true, cx)));
        assert_eq!(sent(), []);
        stage.click_at(at);
        assert_eq!(sent(), [(json!("b"), json!(false))]);
    }
}
