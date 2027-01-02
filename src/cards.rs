//! Cards that plugins offer below a reply. The Harness reads them from the
//! answer and records each decision, so that every client shows the same state.
//! This draws them and sends the clicks.
use super::*;
use crate::sheet::visible;
use crate::view::fill;
use crate::view::*;
use gpui_component::input::Input;

const PLUGIN: &str = "enable_official_plugin";
const PAGE: &str = "create_personalized_page";
/// Places for a new page. The last one is described by the user.
const PLACES: [(&str, &str); 4] = [
    ("sidebar-right", "右侧栏"),
    ("page", "会话 Tab"),
    ("sidebar-left", "全局页面"),
    ("custom", "自行撰写"),
];

/// What a card shows, worked out from its proposal and latest decision.
#[derive(Debug, Default, PartialEq)]
pub struct Face {
    heading: &'static str,
    title: String,
    text: String,
    /// Content that a new page starts with.
    content: String,
    status: &'static str,
    notes: Vec<&'static str>,
    problems: Vec<&'static str>,
    /// Packages whose install scripts wait for permission.
    builds: Vec<String>,
    /// Asks for the place of a new page.
    place: bool,
    /// Verb, label, and whether it is the main action.
    actions: Vec<(&'static str, &'static str, bool)>,
}

fn reason(code: &str) -> &'static str {
    match code {
        "unknown" => "找不到这条推荐，请重新打开会话。",
        "access-denied" => "当前连接没有修改插件的权限。",
        "not-live-root" => "请在原会话中操作这张卡片。",
        "closing" => "服务正在重载，请稍后重试。",
        "invalid-location" => "请选择位置，或填写不超过 1000 字的位置说明。",
        "read-only" => "当前会话为只读，请先切换访问模式。",
        "source-missing" => "页面文件已不存在，请重新提出需求。",
        "transport" => "无法确认操作结果，请查看卡片状态后再重试。",
        _ => "暂时无法执行，请到插件页查看。",
    }
}

/// `found` is the catalog entry of a recommended plugin: `None` while it is
/// read, null when the reply was lost.
pub fn face(card: &Value, decision: &Value, found: Option<&Value>) -> Face {
    let mut face = Face {
        title: s(&card["title"]).into(),
        text: s(&card["brief"]).into(),
        ..Face::default()
    };
    let details = &card["details"];
    match s(&card["action"]) {
        PLUGIN if !s(&details["name"]).is_empty() => plugin(&mut face, decision, found),
        PAGE if PLACES[..3].iter().any(|(slot, _)| details["slot"] == *slot) => {
            face.content = s(&details["initialContent"]).into();
            page(&mut face, decision);
        }
        // A kind this window does not know can only be put aside.
        _ => match decision["phase"].as_str() {
            None => face.actions.push(("dismiss", "暂不需要", false)),
            Some("dismissed") => face.status = "已忽略",
            Some(_) => (),
        },
    }
    // The user agrees to what these say.
    let texts = [&mut face.title, &mut face.text, &mut face.content];
    for text in texts.into_iter().chain(&mut face.builds) {
        *text = visible(text).into_owned();
    }
    face
}

fn plugin(face: &mut Face, decision: &Value, found: Option<&Value>) {
    let phase = decision["phase"].as_str();
    let data = &decision["data"];
    let kind = found.map_or("", |found| s(&found["status"]));
    // An official connector has no details page before it is installed.
    let install = kind == "installable";
    let enabled = kind == "available" && found.is_some_and(|found| found["enabled"] == true);
    let settled = phase.is_some_and(|phase| !matches!(phase, "failed" | "unconfirmed"));
    let blocked: Vec<String> = data["pendingBuilds"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|name| s(name).to_owned())
        .collect();
    face.heading = "推荐插件";
    // Only the catalog tells which plugin this is, and whether enabling it
    // installs something first.
    let asking = found.is_none();
    if let Some(found) = found.filter(|_| install || kind == "available") {
        face.title = localized(&found["title"]).unwrap_or_default().into();
        face.text = localized(&found["description"]).unwrap_or_default().into();
    }
    face.status = match phase {
        Some("dismissed") => "已忽略",
        Some("already-enabled") => "已在插件页开启",
        Some("enabled") if data["application"] == "restart-required" => "已保存，重启 DSH 后生效",
        Some("enabled") => "已启用",
        Some("unconfirmed") => "无法确认是否已启用，可重试",
        Some("failed") if install => "安装失败",
        Some("failed") => "启用失败",
        None if enabled => "已在插件页开启",
        _ => "",
    };
    if phase == Some("failed") {
        if install && !blocked.is_empty() {
            face.notes.push(
                "以下包声明了安装脚本。允许后，脚本会以你的权限在本机运行，之后不再询问。只在信任这些包时允许。",
            );
            face.builds = blocked;
        }
        if data["errorCode"] == "incompatible-version" {
            face.problems
                .push("插件与当前 DSH 版本不兼容，请更新 DSH 后重试。");
        } else if !install && data["errorCode"].is_string() {
            face.problems
                .push("无法启用插件，请打开详情检查错误后重试。");
        }
    }
    let lost = found.is_some_and(|found| found.is_null() || kind == "refused");
    if !settled && lost {
        face.problems
            .push(match found.and_then(|found| found["reason"].as_str()) {
                Some(code) => reason(code),
                None => "无法读取插件信息，请重试。",
            });
    }
    if !install {
        face.actions.push(("details", "查看详情", false));
    }
    if !settled && asking {
        face.notes.push("正在查询插件信息…");
    } else if !settled && !enabled {
        face.notes.push("启用后可在所有会话中使用。");
        if lost {
            face.actions.push(("lookup", "重试", false));
        }
        face.actions.push(("dismiss", "暂不需要", false));
        if !lost {
            face.actions
                .push(match (install, face.builds.is_empty(), phase) {
                    (true, false, _) => ("approve", "允许这些脚本并重试", true),
                    (true, true, _) => ("enable", "安装并启用", true),
                    (false, _, None) => ("enable", "启用", true),
                    (false, _, Some(_)) => ("enable", "重试启用", true),
                });
        }
    } else if enabled
        && found.is_some_and(|found| found["connector"] == true)
        && !matches!(phase, Some("dismissed" | "failed"))
    {
        // The account of a connector is linked by a page of its own.
        face.actions.push(("web", "在网页中连接账号", true));
    }
}

fn page(face: &mut Face, decision: &Value) {
    let phase = decision["phase"].as_str();
    face.heading = "个性化页面";
    face.status = match phase {
        Some("dismissed") => "已忽略",
        Some("creating") => "正在后台创建",
        Some("installing") => "正在安装…",
        Some("cancelled") => "已取消",
        Some("installed") => "已安装",
        Some("kept") => "已保留",
        Some("removed") => "已移除",
        Some("failed") => "创建失败，可重试",
        Some("interrupted") => "创建中断，可重试",
        Some("unconfirmed") => "结果待确认，请重试",
        _ => "",
    };
    match s(&decision["data"]["application"]) {
        _ if phase == Some("failed") => (),
        "restart-required" => face.notes.push("变更已保存，重启 DSH 后生效。"),
        "overridden" => face.notes.push("其他配置覆盖了本次变更。"),
        "failed" => face.problems.push("上一步更改未生效，请到插件页查看。"),
        "cancelled" => face.notes.push("上一步更改已取消。"),
        _ => (),
    }
    match phase {
        None | Some("cancelled" | "failed" | "interrupted" | "unconfirmed") => {
            face.place = true;
            face.notes.push(
                "创建在后台进行，可能耗时较长并消耗大量 token。新页面在网页中显示，可随时移除。",
            );
            face.actions.push(("dismiss", "暂不需要", false));
            let label = if phase.is_none() {
                "创建"
            } else {
                "重新创建"
            };
            face.actions.push(("create", label, true));
        }
        Some("creating") => face.actions.push(("cancel", "取消创建", false)),
        Some("installed" | "kept") => {
            face.actions.push(("undo", "撤销", false));
            face.actions.push(("web", "在网页中打开", true));
        }
        Some("removed") => face.actions.push(("restore", "恢复", true)),
        Some(_) => (),
    }
}

/// The start of a text, and whether anything was cut. A model writes these
/// texts, so their size has no limit.
fn excerpt(text: &str, lines: usize, bytes: usize) -> (&str, bool) {
    let text = text.trim();
    let line = text.match_indices('\n').nth(lines - 1).map(|(at, _)| at);
    let end = line
        .unwrap_or(text.len())
        .min(text.floor_char_boundary(bytes));
    (text[..end].trim_end(), end < text.len())
}

#[derive(Default)]
pub struct Cards {
    /// Proposals and decisions of the session, as the Harness publishes them.
    view: Value,
    /// Catalog entries of recommended plugins, by card.
    found: HashMap<String, Option<Value>>,
    /// The latest request for each of them.
    lookups: HashMap<String, String>,
    /// The clicks that are not done yet, by request.
    pending: HashMap<String, Click>,
    problems: HashMap<String, &'static str>,
    places: HashMap<String, &'static str>,
    custom: HashMap<String, Entity<InputState>>,
    /// The last two of the sessions that are not open.
    kept: HashMap<String, Chosen>,
    /// What each card was last drawn from, and a number for that.
    drawn: HashMap<String, (usize, Value, Option<Value>)>,
    /// The highest of these numbers, over all sessions.
    drawings: usize,
}
/// A click waits for its reply, and then for the state that it led to.
struct Click {
    session: String,
    card: String,
    verb: &'static str,
}
type Chosen = (
    HashMap<String, &'static str>,
    HashMap<String, Entity<InputState>>,
);
impl Cards {
    /// Another session has other cards, maybe with the same ids. What was
    /// chosen on a card, and not sent, waits for its session. A click that was
    /// sent still gets its reply.
    pub fn switch(&mut self, from: &str, to: &str) {
        let mut kept = std::mem::take(&mut self.kept);
        let places = std::mem::take(&mut self.places);
        if !places.is_empty() {
            kept.insert(from.into(), (places, std::mem::take(&mut self.custom)));
        }
        let (places, custom) = kept.remove(to).unwrap_or_default();
        *self = Self {
            pending: std::mem::take(&mut self.pending),
            places,
            custom,
            kept,
            drawings: self.drawings,
            ..Self::default()
        };
    }
    /// A number for what a card says now. The Harness only learns which button
    /// was pressed, and goes by what it knows then. So a click has to find the
    /// same number that was on screen.
    fn version(&mut self, id: &str) -> usize {
        let found = self.found.get(id).and_then(Option::as_ref);
        let decision = self.decision(id);
        if let Some((version, before, known)) = self.drawn.get(id)
            && (before, known.as_ref()) == (decision, found)
        {
            return *version;
        }
        let now = (self.drawings + 1, decision.clone(), found.cloned());
        self.drawn.insert(id.into(), now);
        self.drawings += 1;
        self.drawings
    }
    /// Replies to an old connection never arrive.
    pub fn disconnected(&mut self) {
        self.pending.clear();
        self.lookups.clear();
        self.found.retain(|_, found| found.is_some());
    }
    #[cfg(all(test, not(windows)))]
    pub fn phases(&self) -> impl Iterator<Item = &Value> {
        let all = self.view["decisions"].as_object();
        all.into_iter()
            .flat_map(|all| all.values().map(|decision| &decision["phase"]))
    }
    fn decision(&self, id: &str) -> &Value {
        &self.view["decisions"][id]
    }
    /// The place in the user's own words, from an earlier attempt.
    fn recorded_place(&self, id: &str) -> &str {
        s(&self.decision(id)["data"]["customLocation"])
    }
    fn place(&self, id: &str) -> &'static str {
        let known = |slot: &Value| PLACES.iter().find(|(id, _)| slot == *id).map(|(id, _)| *id);
        let data = &self.decision(id)["data"];
        self.places
            .get(id)
            .copied()
            .or_else(|| data["customLocation"].is_string().then_some("custom"))
            .or_else(|| known(&data["slot"]))
            .or_else(|| known(&self.view["proposals"][id]["details"]["slot"]))
            .unwrap_or("page")
    }
}

impl Desktop {
    pub fn cards_changed(&mut self, view: &Value) {
        let old = std::mem::replace(&mut self.cards.view, view.clone());
        let there = |view: &Value, id: &str| view["proposals"][id].is_object();
        self.cards.found.retain(|id, _| there(view, id));
        self.cards.lookups.retain(|id, _| there(view, id));
        // Also cards that are gone change the height of their row.
        let all = [view, &old].map(|view| view["proposals"].as_object());
        let all = all.into_iter().flatten().flat_map(|cards| cards.keys());
        for id in all.collect::<std::collections::BTreeSet<_>>() {
            let there = |view| there(view, id);
            if there(&old) != there(view) || old["decisions"][id] != view["decisions"][id] {
                // The plugin may have been switched elsewhere meanwhile.
                if self.cards.found.contains_key(id) {
                    self.look_up(id);
                }
                self.remeasure_card(id);
            }
        }
    }
    fn remeasure_card(&mut self, id: &str) {
        if let Some(index) = self.timeline.row_of_offer(id) {
            self.list.remeasure_items(index..index + 1);
        }
    }
    /// Read the name and state of a recommended plugin.
    fn look_up(&mut self, id: &str) {
        self.cards.found.entry(id.into()).or_default();
        let args = json!({"agentId":self.session,"cardId":id});
        let request = uuid::Uuid::new_v4().to_string();
        self.cards.lookups.insert(id.into(), request.clone());
        if !self.start(request, "pluginRecommendations/describe", args, None) {
            self.cards.lookups.remove(id);
            self.cards.found.insert(id.into(), Some(Value::Null));
        }
    }
    /// A plugin was installed or switched, so what is known about the
    /// recommended ones may be wrong.
    pub fn plugins_changed(&mut self, cx: &mut Context<Self>) {
        let known: Vec<_> = self.cards.found.keys().cloned().collect();
        known.iter().for_each(|id| self.look_up(id));
        cx.notify();
    }
    /// Read the state that a click led to. The Harness has recorded it by now,
    /// but it may not be here yet, or another client has already changed it.
    fn confirm_card(&mut self, click: Click) {
        if let Some(request) = self.read_projections() {
            self.cards.pending.insert(request, click);
        }
    }
    /// The state is here, or could not be read.
    pub fn card_confirmed(&mut self, request: &str, read: bool, cx: &mut Context<Self>) {
        let click = self.cards.pending.remove(request);
        let Some(click) = click.filter(|click| click.session == self.session) else {
            return;
        };
        if !read {
            let problem = reason("transport");
            self.cards.problems.insert(click.card.clone(), problem);
        }
        self.remeasure_card(&click.card);
        cx.notify();
    }
    pub fn card_reply(
        &mut self,
        request: &str,
        method: &str,
        result: anyhow::Result<Value>,
        cx: &mut Context<Self>,
    ) {
        let click = self.cards.pending.remove(request);
        let mut lookups = self.cards.lookups.iter();
        let lookup = lookups.find(|(_, latest)| *latest == request);
        let id = &match (&click, lookup) {
            (Some(click), _) if click.session == self.session => click.card.clone(),
            (None, Some((id, _))) => id.clone(),
            // Another session is open, or a later request counts.
            _ => return,
        };
        // The connection was replaced, or the plugin is gone.
        if self.cards.view["proposals"][id].is_null() {
            return;
        }
        if method == "pluginRecommendations/describe" {
            self.cards.lookups.remove(id);
            self.cards
                .found
                .insert(id.into(), Some(result.unwrap_or_default()));
        } else {
            match result {
                Err(_) => {
                    self.cards.problems.insert(id.into(), reason("transport"));
                }
                Ok(done) if matches!(s(&done["status"]), "refused" | "unconfirmed") => {
                    self.cards
                        .problems
                        .insert(id.into(), reason(s(&done["reason"])));
                }
                // Only records change what is on screen. Unlike this reply,
                // they tell their order. It has no decision when the work has
                // only begun.
                Ok(done) => {
                    let decision = &done["decision"];
                    if let Some(click) = click
                        && (decision.is_null() || decision != self.cards.decision(id))
                    {
                        self.confirm_card(click);
                    }
                }
            }
            if self.cards.found.contains_key(id) {
                self.look_up(id);
            }
        }
        self.remeasure_card(id);
        cx.notify();
    }
    fn act_card(&mut self, id: &str, verb: &'static str, cx: &mut Context<Self>) {
        self.cards.problems.remove(id);
        match verb {
            "web" => {
                if !self.url.is_empty() {
                    cx.open_url(&self.url);
                }
            }
            "details" => {
                let name = s(&self.cards.view["proposals"][id]["details"]["name"]).to_owned();
                self.panel(Panel::Plugins, cx);
                self.open_bundle(&name, cx);
            }
            "lookup" => {
                self.cards.found.remove(id);
                self.look_up(id);
            }
            _ => {
                let mut args = json!({"agentId":self.session,"cardId":id,"verb":verb});
                if matches!(verb, "create" | "dismiss")
                    && self.cards.view["proposals"][id]["action"] == PAGE
                {
                    let place = self.cards.place(id);
                    // Without a field, the place is the one chosen before.
                    let text = match self.cards.custom.get(id) {
                        Some(input) => input.read(cx).value().to_string(),
                        None => self.cards.recorded_place(id).to_owned(),
                    };
                    let text = text.trim();
                    if place != "custom" {
                        args["payload"] = json!({"slot":place});
                    } else if (1..=1000).contains(&text.chars().count()) {
                        let slot = &self.cards.view["proposals"][id]["details"]["slot"];
                        args["payload"] = json!({"slot":slot,"customLocation":text});
                    } else if verb == "create" {
                        self.cards
                            .problems
                            .insert(id.into(), reason("invalid-location"));
                        self.remeasure_card(id);
                        cx.notify();
                        return;
                    }
                }
                let request = uuid::Uuid::new_v4().to_string();
                if self.start(request.clone(), "actionCards/act", args, None) {
                    let click = Click {
                        session: self.session.clone(),
                        card: id.into(),
                        verb,
                    };
                    self.cards.pending.insert(request, click);
                } else {
                    self.cards.problems.insert(id.into(), reason("transport"));
                }
            }
        }
        self.remeasure_card(id);
        cx.notify();
    }
    fn pick_place(
        &mut self,
        id: &str,
        place: &'static str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cards.places.insert(id.into(), place);
        self.cards.problems.remove(id);
        if place == "custom" {
            self.custom_place(id, w, cx)
                .update(cx, |input, cx| input.focus(w, cx));
        }
        self.remeasure_card(id);
        cx.notify();
    }
    fn custom_place(
        &mut self,
        id: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let text = self.cards.recorded_place(id).to_owned();
        let make = || {
            cx.new(|cx| {
                InputState::new(w, cx)
                    .placeholder("例如：在左侧加一个入口，打开全屏日历")
                    .default_value(text)
            })
        };
        self.cards
            .custom
            .entry(id.into())
            .or_insert_with(make)
            .clone()
    }
    /// `done` tells whether the turn of the card has ended.
    pub fn offer(&mut self, id: &Arc<str>, done: bool, cx: &mut Context<Self>) -> Div {
        let id: &str = id;
        let card = self.cards.view["proposals"][id].clone();
        // The Harness takes one card per turn, and none from a broken block.
        // As on the web, the source of a card is never shown.
        if card.is_null() {
            let missing = small("这里有一张卡片没有生效，复制消息可查看原文。");
            return div().when(done, |x| x.child(missing.mark("missing-card")));
        }
        if card["action"] == PLUGIN && !self.cards.found.contains_key(id) {
            self.look_up(id);
        }
        let version = self.cards.version(id);
        let found = self.cards.found.get(id).and_then(Option::as_ref);
        let mut face = face(&card, self.cards.decision(id), found);
        face.problems.extend(self.cards.problems.get(id));
        let mut clicks = self.cards.pending.values();
        let pending = clicks.find(|click| click.card == id && click.session == self.session);
        let pending = pending.map(|click| click.verb);
        // What the button would do can have changed.
        let locked = pending.is_some() || self.cards.lookups.contains_key(id);
        let place = self.cards.place(id);
        let key = |name: &str| SharedString::from(format!("{name}-{id}"));
        let custom = self
            .cards
            .custom
            .get(id)
            .filter(|_| place == "custom")
            .cloned();
        // Long texts open in the paged view.
        let words = |name: &'static str, text: &str, lines: usize, bytes: usize| {
            let (head, cut) = excerpt(text, lines, bytes);
            let (title, text) = (face.title.clone(), Arc::<str>::from(text));
            let head = if cut {
                format!("{head}…")
            } else {
                head.to_owned()
            };
            div()
                .text_size(px(13.))
                .line_height(px(21.))
                .child(head)
                .when(cut, |x| {
                    x.child(
                        div()
                            .id(key(name))
                            .cursor_pointer()
                            .text_xs()
                            .text_color(rgb(BLUE))
                            .child("查看全部")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_detail(title.clone(), text.clone(), cx);
                            })),
                    )
                })
        };
        let text = words("brief", &face.text, 6, 700);
        let content = words("content", &face.content, 6, 600);
        col()
            .my_2()
            .w_full()
            .rounded(px(14.))
            .border_1()
            .border_color(rgb(LINE_COLOR))
            .bg(white())
            .p_4()
            .gap_2()
            .when(!face.heading.is_empty() || !face.status.is_empty(), |x| {
                x.child(
                    row()
                        .child(small(face.heading))
                        .child(fill())
                        .child(small(face.status).text_color(rgb(BLUE)).flex_shrink_0()),
                )
            })
            .child(div().font_weight(FontWeight::MEDIUM).child(face.title))
            .when(!face.text.is_empty(), |x| {
                x.child(text.text_color(rgb(MUTED)))
            })
            .when(!face.content.is_empty(), |x| {
                x.child(
                    col()
                        .p_3()
                        .gap_1()
                        .rounded_lg()
                        .bg(rgb(PAPER))
                        .child(small("预填内容"))
                        .child(content),
                )
            })
            .when(face.place, |x| {
                x.child(
                    row()
                        .flex_wrap()
                        .gap_1()
                        .child(small("添加到").mr_1())
                        .children(PLACES.map(|(slot, label)| {
                            let (card, current) = (id.to_owned(), slot == place);
                            row()
                                .id(key(slot))
                                .mark(format!("place-{slot}"))
                                .h(px(28.))
                                .px_3()
                                .rounded_md()
                                .border_1()
                                .border_color(rgb(if current { BLUE } else { LINE_COLOR }))
                                .text_size(px(12.))
                                .cursor_pointer()
                                .when(current, |x| x.bg(rgb(0xeef3ff)).text_color(rgb(BLUE)))
                                .child(label)
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    this.pick_place(&card, slot, w, cx);
                                }))
                        })),
                )
                .when(place == "custom" && custom.is_none(), |x| {
                    let place = self.cards.recorded_place(id).to_owned();
                    x.child(small(place).mark("recorded-place"))
                })
                .children(custom.map(|input| Input::new(&input)))
            })
            .children(face.notes.into_iter().map(|note| {
                div()
                    .mark(format!("text {note}"))
                    .text_xs()
                    .line_height(px(18.))
                    .text_color(rgb(MUTED))
                    .child(note)
            }))
            .when(!face.builds.is_empty(), |x| {
                let names = face.builds.into_iter();
                x.child(
                    col()
                        .font_family(chat::mono(cx))
                        .text_xs()
                        .children(names.map(|name| div().mark(format!("text {name}")).child(name))),
                )
            })
            .children(face.problems.into_iter().map(|problem| {
                div()
                    .text_xs()
                    .line_height(px(18.))
                    .text_color(rgb(RED))
                    .child(problem)
                    .mark("card-problem")
            }))
            .when(!face.actions.is_empty(), |x| {
                x.child(
                    row()
                        .justify_end()
                        .flex_wrap()
                        .children(face.actions.into_iter().map(|(verb, label, main)| {
                            let card = id.to_owned();
                            let label = if pending == Some(verb) {
                                "正在处理…"
                            } else {
                                label
                            };
                            let local = matches!(verb, "web" | "details" | "lookup");
                            row()
                                // A press on the one before is not for this.
                                .id(key(&format!("{verb}-{version}")))
                                .mark(format!("card-{verb}"))
                                .h(px(30.))
                                .px_3()
                                .rounded_md()
                                .text_size(px(13.))
                                .cursor_pointer()
                                .map(|x| {
                                    if main {
                                        x.bg(rgb(BLUE)).text_color(white())
                                    } else {
                                        x.hover(|x| x.bg(rgb(TINT)))
                                    }
                                })
                                .when(locked && !local, |x| x.opacity(0.5))
                                .child(label)
                                .when(!locked || local, |x| {
                                    x.on_click(once(cx.listener(move |this, _, _, cx| {
                                        if this.cards.version(&card) == version {
                                            this.act_card(&card, verb, cx);
                                        }
                                    })))
                                })
                        })),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::{Cards, Face, excerpt, face};
    use serde_json::{Value, json};

    fn plugin() -> Value {
        json!({"action":"enable_official_plugin","title":"语音","brief":"说明","details":{"name":"@deepseek-ai/x"}})
    }
    fn page() -> Value {
        json!({"action":"create_personalized_page","title":"日历","brief":"月视图",
            "details":{"slot":"page","initialContent":"1 日 开会"}})
    }
    fn verbs(face: &Face) -> Vec<&'static str> {
        face.actions.iter().map(|(verb, ..)| *verb).collect()
    }
    #[test]
    fn a_card_shows_every_character() {
        let (odd, shown) = ("a\u{202e}b", r"a\u{202e}b");
        let card = json!({"action":"create_personalized_page","title":odd,"brief":odd,
            "details":{"slot":"page","initialContent":odd}});
        let card = face(&card, &Value::Null, None);
        assert_eq!([card.title, card.text, card.content], [shown; 3]);
        let found = json!({"status":"installable","title":odd,"description":odd});
        let blocked = json!({"phase":"failed","data":{"pendingBuilds":[odd]}});
        let card = face(&plugin(), &blocked, Some(&found));
        assert_eq!([&card.title, &card.text, &card.builds[0]], [shown; 3]);
    }
    /// Until the catalog replied, the same button could install something.
    #[test]
    fn nothing_is_enabled_before_the_plugin_is_known() {
        let card = face(&plugin(), &Value::Null, None);
        assert_eq!(verbs(&card), ["details"]);
        let failed = json!({"phase":"failed"});
        assert_eq!(verbs(&face(&plugin(), &failed, None)), ["details"]);
        let install = json!({"status":"installable","title":"a","description":""});
        let card = face(&plugin(), &Value::Null, Some(&install));
        assert_eq!(
            card.actions.last().unwrap(),
            &("enable", "安装并启用", true)
        );
    }
    #[test]
    fn a_plugin_is_only_enabled_when_it_can_be() {
        let ready = json!({"status":"available","title":{"zh":"语音输入"},"description":"转写","enabled":false});
        let open = face(&plugin(), &Value::Null, Some(&ready));
        assert_eq!(
            (open.title.as_str(), open.text.as_str()),
            ("语音输入", "转写")
        );
        assert_eq!(verbs(&open), ["details", "dismiss", "enable"]);
        // The catalog cannot be read, or refuses the plugin.
        for lost in [
            Value::Null,
            json!({"status":"refused","reason":"unavailable"}),
        ] {
            let card = face(&plugin(), &Value::Null, Some(&lost));
            assert_eq!(verbs(&card), ["details", "lookup", "dismiss"]);
            assert_eq!((card.title.as_str(), card.problems.len()), ("语音", 1));
        }
        let on = json!({"status":"available","title":"a","description":"","enabled":true});
        assert_eq!(
            verbs(&face(&plugin(), &Value::Null, Some(&on))),
            ["details"]
        );
    }
    #[test]
    fn decisions_of_any_client_settle_the_card() {
        let ready = json!({"status":"available","title":"a","description":"","enabled":false});
        for (phase, text) in [("enabled", "已启用"), ("dismissed", "已忽略")] {
            let card = face(&plugin(), &json!({"phase":phase}), Some(&ready));
            assert_eq!((card.status, verbs(&card)), (text, vec!["details"]));
        }
        let restart = json!({"phase":"enabled","data":{"application":"restart-required"}});
        assert!(face(&plugin(), &restart, None).status.contains("重启"));
        let failed = json!({"phase":"failed","data":{"errorCode":"incompatible-version"}});
        let card = face(&plugin(), &failed, Some(&ready));
        assert_eq!(card.actions.last().unwrap().1, "重试启用");
        assert!(card.problems[0].contains("不兼容"));
    }
    #[test]
    fn install_scripts_are_named_before_they_are_allowed() {
        let connector = json!({"status":"installable","title":"邮箱","description":"收发"});
        let first = face(&plugin(), &Value::Null, Some(&connector));
        assert_eq!(verbs(&first), ["dismiss", "enable"]);
        let blocked = json!({"phase":"failed","data":{"pendingBuilds":["native@1"]}});
        let card = face(&plugin(), &blocked, Some(&connector));
        assert_eq!(
            (card.builds.as_slice(), verbs(&card)),
            (&["native@1".to_owned()][..], vec!["dismiss", "approve"])
        );
        // Without the connector the names mean nothing.
        let ready = json!({"status":"available","title":"a","description":"","enabled":false});
        assert!(face(&plugin(), &blocked, Some(&ready)).builds.is_empty());
        let linked = json!({"status":"available","title":"a","description":"","enabled":true,"connector":true});
        assert_eq!(
            verbs(&face(&plugin(), &json!({"phase":"enabled"}), Some(&linked))),
            ["details", "web"]
        );
    }
    #[test]
    fn a_page_can_be_created_cancelled_undone_and_restored() {
        for (phase, expected) in [
            (None, vec!["dismiss", "create"]),
            (Some("creating"), vec!["cancel"]),
            (Some("installing"), vec![]),
            (Some("installed"), vec!["undo", "web"]),
            (Some("removed"), vec!["restore"]),
            (Some("failed"), vec!["dismiss", "create"]),
            (Some("dismissed"), vec![]),
        ] {
            let card = face(&page(), &json!({"phase":phase}), None);
            assert_eq!(verbs(&card), expected, "{phase:?}");
            assert_eq!(card.place, expected.contains(&"create"));
            assert_eq!(card.content, "1 日 开会");
        }
    }
    #[test]
    fn unknown_cards_can_be_put_aside() {
        for card in [
            json!({"action":"future","title":"a","brief":"b","details":{}}),
            // Known kinds with unusable fields.
            json!({"action":"enable_official_plugin","title":"a","brief":"b","details":{}}),
            json!({"action":"create_personalized_page","title":"a","brief":"b","details":{"slot":"moon"}}),
        ] {
            assert_eq!(verbs(&face(&card, &Value::Null, None)), ["dismiss"]);
            assert!(verbs(&face(&card, &json!({"phase":"dismissed"}), None)).is_empty());
        }
    }
    #[test]
    fn long_texts_are_cut_at_a_character() {
        assert_eq!(excerpt(" 一\n二 ", 6, 600), ("一\n二", false));
        assert_eq!(excerpt("一\n二\n三", 2, 600), ("一\n二", true));
        assert_eq!(excerpt("一二三", 2, 7), ("一二", true));
        assert_eq!(excerpt("", 2, 7), ("", false));
    }
    /// A card of another session can have the same id.
    #[test]
    fn a_number_is_only_for_one_session() {
        let mut cards = Cards::default();
        let old = cards.version("a");
        assert_eq!(cards.version("a"), old);
        cards.switch("here", "there");
        assert_ne!(cards.version("a"), old);
    }
    #[test]
    fn the_place_is_the_users_then_the_recorded_one() {
        let mut cards = Cards {
            view: json!({"proposals":{"a":page()},"decisions":{}}),
            ..Cards::default()
        };
        assert_eq!(cards.place("a"), "page");
        cards.view["decisions"]["a"] = json!({"data":{"slot":"sidebar-left"}});
        assert_eq!(cards.place("a"), "sidebar-left");
        cards.view["decisions"]["a"]["data"]["customLocation"] = json!("左上角");
        assert_eq!(cards.place("a"), "custom");
        cards.places.insert("a".into(), "sidebar-right");
        assert_eq!(cards.place("a"), "sidebar-right");
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    mod window {
        use super::page;
        use crate::{
            Desktop,
            harness::{Job, Update},
            screens::Stage,
            timeline::Batch,
        };
        use gpui::{Context, Window};
        use serde_json::{Value, json};
        use std::sync::mpsc::Receiver;

        /// A reply that offers a card, in a turn that ended.
        fn reply(stage: &mut Stage) {
            let text = "```action-card\n{}\n```";
            let message = json!({"id":"m","content":[{"type":"text","text":text}]});
            let events = [
                ("turn/start", json!({"turn":90})),
                (
                    "assistant/message",
                    json!({"turn":90,"step":1,"message":message}),
                ),
                ("turn/end", json!({"turn":90})),
            ];
            for (seq, (kind, data)) in (900_001..).zip(events) {
                let event = json!({"seq":seq,"time":seq,"type":kind,"data":data});
                let batch = Batch::read(&event);
                let epoch = stage.act(|app, _, _| app.epoch);
                stage.tell(Update::Event(epoch, seq, kind.into(), batch, Value::Null));
                if kind == "assistant/message" {
                    stage.act(|app, _, _| app.list.scroll_to_end());
                    assert!(!stage.shows("missing-card"), "it can still arrive");
                }
            }
            stage.act(|app, _, _| app.list.scroll_to_end());
        }
        /// Something that is not shown is at least mentioned.
        #[test]
        fn a_card_that_was_not_taken_is_mentioned() {
            let (mut stage, _jobs) = Stage::alone();
            reply(&mut stage);
            assert!(stage.shows("missing-card"));
            let cards = json!({"actionCards":{"proposals":{"m":page()},"decisions":{}}});
            stage.tell(Update::Projections(0, 0, cards));
            assert!(!stage.shows("missing-card") && stage.shows("card-create"));
            // The plugin was switched off.
            stage.tell(Update::Projections(0, 1, json!({"actionCards":null})));
            assert!(stage.shows("missing-card") && !stage.shows("card-create"));
        }
        /// The catalog is asked again after a change, and the last answer
        /// counts, whatever order they come in.
        #[test]
        fn a_card_knows_the_current_state_of_its_plugin() {
            let (mut stage, jobs) = Stage::alone();
            reply(&mut stage);
            let cards = json!({"actionCards":{"proposals":{"m":super::plugin()},"decisions":{}}});
            stage.tell(Update::Projections(0, 0, cards));
            let asked = || -> Vec<String> {
                let asked = jobs.try_iter().filter_map(|job| match job {
                    Job::Long(id, "pluginRecommendations/describe", ..) => Some(id),
                    _ => None,
                });
                asked.collect()
            };
            stage.shows("");
            let first = asked();
            assert_eq!(first.len(), 1);
            let changed = json!({"type":"emit","event":"plugin-manager/changed","args":[]});
            stage.tell(Update::Interaction(changed.clone()));
            let second = asked();
            assert_eq!(second.len(), 1);
            let found = |enabled: bool| {
                Ok(json!({"status":"available","title":"a","description":"","enabled":enabled}))
            };
            let method = "pluginRecommendations/describe";
            stage.tell(Update::Long(second[0].clone(), method, found(true)));
            stage.tell(Update::Long(first[0].clone(), method, found(false)));
            assert!(stage.shows("card-details") && !stage.shows("card-enable"));
            // Until it answers, a button could do something else.
            stage.tell(Update::Interaction(changed.clone()));
            stage.tell(Update::Long(asked()[0].clone(), method, found(false)));
            stage.tell(Update::Interaction(changed.clone()));
            let last = asked();
            let clicked = |stage: &mut Stage| {
                stage.click("card-enable");
                jobs.try_iter()
                    .any(|job| matches!(job, Job::Long(_, "actionCards/act", ..)))
            };
            assert!(!clicked(&mut stage));
            stage.tell(Update::Long(last[0].clone(), method, found(false)));
            assert!(clicked(&mut stage));
            // Nobody asks about a card that is gone.
            stage.tell(Update::Projections(0, 1, json!({"actionCards":null})));
            asked();
            stage.tell(Update::Interaction(changed));
            assert!(asked().is_empty());
        }
        /// The scripts are on screen when the user allows them, and so is what
        /// they can do. The Harness kept their names with the card, and allows
        /// no others.
        #[test]
        fn scripts_are_allowed_where_they_are_named() {
            let (mut stage, jobs) = Stage::alone();
            reply(&mut stage);
            let data = json!({"pendingBuilds":["native@1","@a/b@2"]});
            let decision = json!({"cardId":"m","phase":"failed","data":data});
            let proposals = json!({"m":super::plugin()});
            let cards = json!({"proposals":proposals,"decisions":{"m":decision}});
            stage.tell(Update::Projections(0, 0, json!({"actionCards":cards})));
            let method = "pluginRecommendations/describe";
            let found = json!({"status":"installable","title":"邮箱","description":"收发"});
            let asked = sent(&jobs, method).remove(0);
            stage.tell(Update::Long(asked, method, Ok(found)));
            stage.act(|app, _, _| app.list.scroll_to_end());
            let risk = "以下包声明了安装脚本。允许后，脚本会以你的权限在本机运行，\
                        之后不再询问。只在信任这些包时允许。";
            stage.above("card-approve", &["native@1", "@a/b@2", risk]);
            stage.click("card-approve");
            let acts = jobs.try_iter().filter_map(|job| match job {
                Job::Long(_, ACT, args, _) => Some(args),
                _ => None,
            });
            let approved = json!({"agentId":"test","cardId":"m","verb":"approve"});
            assert_eq!(acts.collect::<Vec<_>>(), [approved]);
        }
        /// The session, a script, and the name in the catalog.
        type State<'a> = (&'a str, &'a str, &'a str);
        /// The card of a plugin that could not be installed without the script.
        fn show(
            app: &mut Desktop,
            (session, script, title): State,
            w: &mut Window,
            cx: &mut Context<Desktop>,
        ) {
            if app.session != session {
                app.select(session.into(), w, cx);
            }
            let data = json!({"pendingBuilds":[script]});
            let decisions = json!({"m":{"cardId":"m","phase":"failed","data":data}});
            let cards = json!({"proposals":{"m":super::plugin()},"decisions":decisions});
            let seq = app.timeline.last.unwrap_or_default();
            let cards = json!({"actionCards":cards});
            app.apply(Update::Projections(app.epoch, seq, cards), w, cx);
            if app.cards.lookups.is_empty() && title != "邮箱" {
                app.plugins_changed(cx);
            }
            if let Some(id) = app.cards.lookups.get("m").cloned() {
                let found = json!({"status":"installable","title":title,"description":""});
                let method = "pluginRecommendations/describe";
                app.apply(Update::Long(id, method, Ok(found)), w, cx);
            }
        }
        /// A card can change while its button is held, or right in front of
        /// the click. The Harness goes by what it says then, so the user has to
        /// see that first.
        #[test]
        fn a_click_is_for_what_the_card_said() {
            let seen: State = ("here", "one@1", "邮箱");
            let others = [
                seen,
                ("here", "two@2", "邮箱"),
                ("here", "one@1", "日历"),
                // Cards of another session can have the same ids.
                ("there", "one@1", "邮箱"),
            ];
            for (other, held) in others
                .iter()
                .flat_map(|other| [(other, true), (other, false)])
            {
                let (mut stage, jobs) = Stage::alone();
                let open = |stage: &mut Stage, state: State| {
                    // The catalog is only asked when the card is on screen.
                    stage.act(|app, w, cx| show(app, state, w, cx));
                    reply(stage);
                    stage.draw();
                    stage.act(|app, w, cx| show(app, state, w, cx));
                    stage.act(|app, _, _| app.list.scroll_to_end());
                    stage.place("card-approve").center()
                };
                let at = open(&mut stage, seen);
                if held {
                    stage.press_at(at);
                    if other.0 == seen.0 {
                        stage.act(|app, w, cx| show(app, *other, w, cx));
                        assert_eq!(stage.place("card-approve").center(), at);
                    } else {
                        assert_eq!(open(&mut stage, *other), at);
                    }
                    stage.release_at(at);
                } else {
                    stage.early_click_at(at, |app, w, cx| show(app, *other, w, cx));
                }
                let clicks = sent(&jobs, ACT).len();
                assert_eq!(clicks, usize::from(*other == seen), "{other:?} {held}");
                if *other != seen && other.0 == seen.0 {
                    stage.click("card-approve");
                    assert_eq!(sent(&jobs, ACT).len(), 1, "{other:?} {held}");
                }
            }
        }
        /// The Harness takes one card of a message.
        #[test]
        fn a_second_card_is_mentioned_as_well() {
            let (mut stage, _jobs) = Stage::alone();
            let text = "```action-card\n{}\n```\n\n".repeat(2);
            let message = json!({"id":"m","content":[{"type":"text","text":text}]});
            let data = json!({"turn":90,"step":1,"message":message});
            for (seq, kind, data) in [
                (900_001, "assistant/message", data),
                (900_002, "turn/end", json!({"turn":90})),
            ] {
                let event = json!({"seq":seq,"time":seq,"type":kind,"data":data});
                stage.tell(Update::Event(
                    0,
                    seq,
                    kind.into(),
                    Batch::read(&event),
                    Value::Null,
                ));
            }
            let cards = json!({"actionCards":{"proposals":{"m":page()},"decisions":{}}});
            stage.tell(Update::Projections(0, 0, cards));
            stage.act(|app, _, _| app.list.scroll_to_end());
            assert!(stage.shows("card-create") && stage.shows("missing-card"));
        }
        /// What was written on a card waits until its session is opened again.
        #[test]
        fn a_place_is_kept_while_another_session_is_open() {
            let (mut stage, jobs) = Stage::alone();
            let show = |stage: &mut Stage| {
                reply(stage);
                let epoch = stage.act(|app, _, _| app.epoch);
                let cards = json!({"proposals":{"m":page()},"decisions":{}});
                stage.tell(Update::Projections(epoch, 1, json!({"actionCards":cards})));
            };
            show(&mut stage);
            stage.click("place-custom");
            stage.act(|app, w, cx| {
                let input = app.cards.custom["m"].clone();
                input.update(cx, |input, cx| input.set_value("报告旁边", w, cx));
                app.select("other".into(), w, cx);
                // A session that was forked has cards with the same ids.
                assert!(app.cards.view.is_null() && app.cards.custom.is_empty());
                app.select("test".into(), w, cx);
                // As after a lost connection.
                app.select("test".into(), w, cx);
            });
            show(&mut stage);
            stage.click("card-create");
            let sent = jobs.try_iter().find_map(|job| match job {
                Job::Long(_, "actionCards/act", args, _) => Some(args),
                _ => None,
            });
            assert_eq!(sent.unwrap()["payload"]["customLocation"], "报告旁边");
        }
        fn view(phase: &str) -> Value {
            let decisions = json!({"m":{"cardId":"m","phase":phase}});
            json!({"proposals":{"m":page()},"decisions":decisions})
        }
        /// The page of a card, in the state that a record brought.
        fn state(epoch: u64, seq: u64, phase: &str) -> Update {
            Update::Projections(epoch, seq, json!({"actionCards":view(phase)}))
        }
        fn phase(stage: &mut Stage) -> Value {
            stage.act(|app, _, _| app.cards.decision("m")["phase"].clone())
        }
        /// The requests of one kind since the last call.
        fn sent(jobs: &Receiver<Job>, kind: &str) -> Vec<String> {
            let jobs = jobs.try_iter().filter_map(|job| match job {
                Job::Long(id, method, ..) if method == kind => Some(id),
                _ => None,
            });
            jobs.collect()
        }
        const ACT: &str = "actionCards/act";
        const READ: &str = "session/projections";
        fn settled(stage: &mut Stage, id: &str, phase: &str) {
            let decision = json!({"cardId":"m","phase":phase});
            let done = json!({"status":"settled","decision":decision});
            stage.tell(Update::Long(id.into(), ACT, Ok(done)));
        }
        /// The request for the state of a session.
        fn read(jobs: &Receiver<Job>, session: &str) -> String {
            let read = jobs.try_iter().find_map(|job| match job {
                Job::Long(id, READ, args, _) => Some((id, args)),
                _ => None,
            });
            let (id, args) = read.unwrap();
            assert_eq!(args, json!({"request":{"sessionId":session}}));
            id
        }
        /// The state of the session up to one record.
        fn current(stage: &mut Stage, id: &str, seq: u64, phase: &str) {
            let now = json!({"asOf":seq,"actionCards":view(phase)});
            stage.tell(Update::Long(id.into(), READ, Ok(now)));
        }
        /// Another client can act on the card before the reply arrives.
        #[test]
        fn a_late_reply_does_not_bring_back_an_older_decision() {
            let (mut stage, jobs) = Stage::alone();
            reply(&mut stage);
            stage.tell(state(0, 900_010, "installed"));
            let undo = |stage: &mut Stage| {
                stage.click("card-undo");
                stage.click("card-undo");
                sent(&jobs, ACT)
            };
            // The reply comes before the record that it is about.
            let click = undo(&mut stage);
            assert_eq!(click.len(), 1, "it waits for the reply");
            settled(&mut stage, &click[0], "removed");
            let read = sent(&jobs, READ);
            assert_eq!(read.len(), 1);
            assert!(undo(&mut stage).is_empty(), "and for the new state");
            current(&mut stage, &read[0], 900_011, "removed");
            assert_eq!(phase(&mut stage), "removed");
            // The record comes first, and nothing is missing.
            stage.tell(state(0, 900_012, "installed"));
            let click = undo(&mut stage);
            stage.tell(state(0, 900_013, "removed"));
            settled(&mut stage, &click[0], "removed");
            assert!(sent(&jobs, READ).is_empty());
            // It was restored elsewhere before the reply.
            stage.tell(state(0, 900_014, "installed"));
            let click = undo(&mut stage);
            stage.tell(state(0, 900_015, "removed"));
            stage.tell(state(0, 900_016, "installed"));
            settled(&mut stage, &click[0], "removed");
            assert_eq!(phase(&mut stage), "installed");
            let read = sent(&jobs, READ);
            assert!(undo(&mut stage).is_empty());
            current(&mut stage, &read[0], 900_016, "installed");
            assert_eq!(phase(&mut stage), "installed");
            // What was read can be older than what arrived since.
            let click = undo(&mut stage);
            assert_eq!(click.len(), 1, "the wait is over");
            settled(&mut stage, &click[0], "removed");
            let read = sent(&jobs, READ);
            stage.tell(state(0, 900_018, "kept"));
            current(&mut stage, &read[0], 900_017, "removed");
            assert_eq!(phase(&mut stage), "kept");
        }
        /// The plugin can go while the state after a click is read.
        #[test]
        fn a_click_does_not_bring_back_a_plugin() {
            let (mut stage, jobs) = Stage::alone();
            reply(&mut stage);
            stage.tell(state(0, 900_010, "installed"));
            stage.click("card-undo");
            stage.click("card-undo");
            settled(&mut stage, &sent(&jobs, ACT)[0], "removed");
            let clicked = sent(&jobs, READ);
            let changed = json!({"type":"emit","event":"plugin-manager/changed","args":[]});
            stage.tell(Update::Interaction(changed));
            let gone = Ok(json!({"asOf":900_011,"actionCards":null}));
            stage.tell(Update::Long(sent(&jobs, READ).remove(0), READ, gone));
            current(&mut stage, &clicked[0], 900_011, "removed");
            assert!(
                stage.act(|app, _, _| app.cards.view.is_null() && app.cards.pending.is_empty())
            );
        }
        /// A page is created for minutes, but the reply comes at once. It does
        /// not tell the state.
        #[test]
        fn a_page_that_is_being_created_waits_for_its_state() {
            let (mut stage, jobs) = Stage::alone();
            reply(&mut stage);
            let new = json!({"actionCards":{"proposals":{"m":page()},"decisions":{}}});
            let first = Update::Projections(0, 900_010, new);
            for (before, seq) in [(first, 900_011), (state(0, 900_012, "failed"), 900_013)] {
                stage.tell(before);
                stage.act(|app, _, _| app.list.scroll_to_end());
                stage.click("card-create");
                let click = sent(&jobs, ACT).remove(0);
                let begun = json!({"status":"accepted"});
                stage.tell(Update::Long(click, ACT, Ok(begun)));
                let read = read(&jobs, "test");
                stage.click("card-create");
                assert!(sent(&jobs, ACT).is_empty(), "it was clicked before");
                current(&mut stage, &read, seq, "creating");
                assert!(stage.shows("card-cancel") && !stage.shows("card-create"));
                // It is where the other button was.
                stage.click_again("card-cancel");
                assert!(sent(&jobs, ACT).is_empty());
            }
        }
        /// Then nobody knows whether the card is up to date.
        #[test]
        fn a_state_that_cannot_be_read_is_reported() {
            let (mut stage, jobs) = Stage::alone();
            reply(&mut stage);
            stage.tell(state(0, 900_010, "installed"));
            let gone = json!({"asOf":null,"actionCards":null});
            for lost in [Err(anyhow::anyhow!("timeout")), Ok(gone)] {
                stage.click("card-undo");
                settled(&mut stage, &sent(&jobs, ACT)[0], "removed");
                assert!(!stage.shows("card-problem"));
                stage.tell(Update::Long(read(&jobs, "test"), READ, lost));
                assert!(stage.shows("card-problem"));
                assert_eq!(phase(&mut stage), "installed");
            }
            stage.click("card-undo");
            assert_eq!(sent(&jobs, ACT).len(), 1);
        }
        /// A session that was forked has cards with the same ids.
        #[test]
        fn a_reply_belongs_to_the_session_of_the_click() {
            let (mut stage, jobs) = Stage::alone();
            let open = |stage: &mut Stage, session: &str| {
                stage.act(|app, w, cx| app.select(session.into(), w, cx));
                reply(stage);
                let epoch = stage.act(|app, _, _| app.epoch);
                stage.tell(state(epoch, 900_010, "installed"));
            };
            let free = |stage: &mut Stage| {
                stage.click("card-undo");
                sent(&jobs, ACT).pop()
            };
            open(&mut stage, "test");
            let click = free(&mut stage).unwrap();
            open(&mut stage, "fork");
            let other = free(&mut stage).unwrap();
            settled(&mut stage, &click, "removed");
            assert!(free(&mut stage).is_none(), "this one is still waiting");
            // Back in the first session, where the click was settled.
            open(&mut stage, "test");
            let click = free(&mut stage).unwrap();
            settled(&mut stage, &click, "removed");
            let first = read(&jobs, "test");
            // The other still waits, and the answer is not about it.
            open(&mut stage, "fork");
            current(&mut stage, &first, 900_020, "removed");
            assert_eq!(phase(&mut stage), "installed");
            assert!(free(&mut stage).is_none());
            settled(&mut stage, &other, "removed");
            current(&mut stage, &read(&jobs, "fork"), 900_020, "removed");
            assert_eq!(phase(&mut stage), "removed");
            // An old connection has nothing to say anymore.
            stage.click("card-restore");
            let lost = sent(&jobs, ACT).pop().unwrap();
            stage.act(|app, _, _| app.cards.disconnected());
            settled(&mut stage, &lost, "installed");
            assert!(sent(&jobs, READ).is_empty());
        }
        #[test]
        fn a_page_is_created_again_in_the_same_place() {
            let (mut stage, jobs) = Stage::alone();
            reply(&mut stage);
            let failed = json!({"phase":"failed","data":{"slot":"page","customLocation":"左侧"}});
            let cards = json!({"proposals":{"m":page()},"decisions":{"m":failed}});
            stage.tell(Update::Projections(0, 0, json!({"actionCards":cards})));
            jobs.try_iter().for_each(drop);
            assert!(stage.shows("recorded-place"));
            stage.click("card-create");
            let sent = jobs.try_iter().find_map(|job| match job {
                Job::Long(_, "actionCards/act", args, _) => Some(args),
                _ => None,
            });
            assert_eq!(sent.unwrap()["payload"]["customLocation"], "左侧");
        }
    }
}
