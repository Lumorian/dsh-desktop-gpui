//! Commands and skills, typed after a slash. A line that names a command runs
//! it and never reaches the model.
use super::*;
use crate::{aim::Target, place::Place, view::*};
use gpui_component::input::{Escape, IndentInline, MoveDown, MoveUp};

/// First-party commands: definition, Chinese spelling, title, description and
/// icon, in the order in which dsh web lists them.
const KNOWN: [(&str, &str, &str, &str, &str); 6] = [
    (
        "command-goal",
        "目标",
        "目标",
        "设置或查看长期任务目标",
        "goal",
    ),
    (
        "plan-mode",
        "计划",
        "计划",
        "进入或退出计划模式",
        "list-todo",
    ),
    (
        "command-feedback",
        "反馈",
        "反馈",
        "发送关于当前会话的反馈",
        "message-square",
    ),
    (
        "command-compact",
        "压缩",
        "压缩",
        "压缩以上对话内容",
        "fold-vertical",
    ),
    (
        "permission-presets",
        "权限",
        "权限",
        "切换访问模式（沙箱与审批策略）",
        "shield",
    ),
    (
        "session-log-export",
        "导出",
        "下载日志",
        "将当前会话内容导出为 ZIP",
        "download",
    ),
];
/// The skills in a reply. Not every session has them, and then it says so.
pub fn skills(reply: anyhow::Result<Value>) -> anyhow::Result<Vec<Value>> {
    match reply {
        Ok(list) => Ok(list["skills"].as_array().cloned().unwrap_or_default()),
        Err(e) if e.to_string().contains("skill registry is absent") => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}
fn known(command: &Value) -> Option<usize> {
    let id = s(&command["definitionId"]).strip_prefix("@deepseek-ai/dsh-")?;
    KNOWN.iter().position(|(known, ..)| *known == id)
}
/// A command by its name, or a first-party one by its Chinese spelling.
fn find<'a>(commands: &'a [Value], name: &str) -> Option<&'a Value> {
    let alias = |command: &&Value| known(command).is_some_and(|at| KNOWN[at].1 == name);
    commands
        .iter()
        .find(|command| command["name"] == name)
        .or_else(|| commands.iter().find(alias))
}
/// The name after a leading slash, and what follows it.
fn split(text: &str) -> Option<(&str, &str)> {
    let line = text.trim().strip_prefix('/')?;
    Some(line.split_at(line.find(char::is_whitespace).unwrap_or(line.len())))
}
fn name(text: &str) -> Option<&str> {
    split(text).map(|(name, _)| name)
}

/// What a name after the slash stands for. Another plugin can take the name
/// while its line is written, and the line is not for that one.
#[derive(Clone, Debug, PartialEq)]
pub struct Meaning {
    pub name: String,
    pub what: What,
}
#[derive(Clone, Debug, PartialEq)]
pub enum What {
    /// Nothing has this name, so the line is a message like any other.
    Text,
    /// Which one, and whether it reads a text. One that reads nothing leaves a
    /// line with a text to the model.
    Command(String, bool),
    Skill(String),
}
impl Meaning {
    /// Where a line goes with this meaning.
    fn of(&self, text: &str) -> What {
        let bare = split(text).is_none_or(|(_, args)| args.trim().is_empty());
        match &self.what {
            What::Command(_, false) if !bare => What::Text,
            What::Command(id, _) => What::Command(id.clone(), true),
            what => what.clone(),
        }
    }
}
/// A line that begins with a name, and what it stands for. The Harness goes by
/// the name, so that is looked up again when something took a while.
#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    text: String,
    own: What,
}
impl Line {
    pub fn new(text: String, own: What) -> Self {
        Self { text, own }
    }
    /// A command comes before a skill. Then it does not matter which skills
    /// there are.
    pub fn runs(&self) -> bool {
        matches!(self.own, What::Command(..))
    }
    /// Says why the line must not be sent, if its name stands for something
    /// else now.
    pub fn check(&self, commands: &[Value], skills: &[Value]) -> Result<(), String> {
        let name = name(&self.text).unwrap_or_default();
        let what = look_up(commands, skills, name);
        let name = name.to_owned();
        let now = Meaning { name, what };
        match now.of(&self.text) {
            what if what == self.own => Ok(()),
            what => Err(changed(&now.name, &self.own, &what)),
        }
    }
}
fn reads(command: &Value) -> bool {
    command["input"].is_object()
}
/// Tells a command or a skill from another one of its name. Not every plugin
/// gives its command an id. Then all that is told about it counts.
fn definition(listed: &Value) -> String {
    let ids = ["definitionId", "path"].map(|key| s(&listed[key]));
    let id = ids.into_iter().find(|id| !id.is_empty());
    id.map_or_else(|| listed.to_string(), str::to_owned)
}

/// What has a name. A command comes before a skill.
fn look_up(commands: &[Value], skills: &[Value], name: &str) -> What {
    if let Some(command) = find(commands, name) {
        return What::Command(definition(command), reads(command));
    }
    let skill = skills.iter().find(|skill| skill["name"] == name);
    skill.map_or(What::Text, |skill| What::Skill(definition(skill)))
}
/// Why a line is not sent whose name stands for something else by now.
fn changed(name: &str, own: &What, now: &What) -> String {
    let own = match (own, now) {
        (What::Command(..), What::Command(..)) => "那条指令",
        (_, What::Command(..)) => {
            return "现在有同名的指令，消息未发送。要执行指令，请从列表里选择".into();
        }
        (What::Command(..), What::Skill(_)) => {
            return "当前会话没有这条指令，未发送。现在有同名的技能，要使用请从列表里选择".into();
        }
        (What::Command(..), What::Text) => {
            return "当前会话没有这条指令，未发送。要作为消息发送，请去掉开头的 /".into();
        }
        (What::Text, _) => {
            return "现在有同名的技能，消息未发送。要使用技能，请从列表里选择".into();
        }
        (What::Skill(_), _) => "那个技能",
    };
    format!("「/{name}」不再是写下时的{own}，未发送。要继续，请重新输入名字，或从列表里选择")
}

#[derive(Debug, PartialEq)]
pub enum Route {
    /// Ordinary text, or a skill. Both go to the model.
    Message,
    Run {
        line: String,
        /// The command reads its line, which may have to be corrected.
        input: bool,
    },
    /// Commands that a web page completes, and this window as well.
    Export,
    Access,
    Refused(String),
}
/// What sending this text means. Follows the rules of dsh web, so that a line
/// means the same in both.
pub fn route(commands: &[Value], text: &str, file: bool) -> Route {
    let Some((name, args)) = split(text) else {
        return Route::Message;
    };
    let Some(command) = find(commands, name) else {
        return Route::Message;
    };
    let input = reads(command);
    let bare = args.trim().is_empty();
    if !input && !bare {
        return Route::Message;
    }
    if file && command["input"]["attachments"] != true {
        return Route::Refused(format!("/{name} 不接受附件，请先移除附件"));
    }
    match known(command).map(|at| KNOWN[at].0) {
        Some("session-log-export") => Route::Export,
        Some("permission-presets") if bare => Route::Access,
        _ => {
            // As in dsh web, a plain space ends the name. The Harness does not
            // take a wide one for its end.
            let args = args.strip_prefix(char::is_whitespace);
            let args = args.map_or(String::new(), |args| format!(" {args}"));
            let line = format!("/{}{args}", s(&command["name"]));
            Route::Run { line, input }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    title: String,
    text: String,
    icon: &'static str,
    skill: bool,
    definition: String,
    /// Picking it leaves room for what the command reads.
    input: bool,
}
impl Entry {
    fn meaning(&self) -> Meaning {
        let id = self.definition.clone();
        let what = if self.skill {
            What::Skill(id)
        } else {
            What::Command(id, self.input)
        };
        Meaning {
            name: self.name.clone(),
            what,
        }
    }
}
/// Entries for the text after the slash, commands before skills.
pub fn matches(commands: &[Value], skills: &[Value], query: &str) -> Vec<Entry> {
    let query = query.to_lowercase();
    let mut found = Vec::new();
    for (at, command) in commands.iter().enumerate() {
        let name = s(&command["name"]);
        let face = known(command).map(|at| (at, KNOWN[at]));
        let alias = face.map_or("", |(_, face)| face.1);
        let title = face.map_or("", |(_, face)| face.2);
        let rank = if name.starts_with(&query) || alias.starts_with(&query) {
            0
        } else if name.contains(&query) || title.contains(&query) {
            1
        } else {
            continue;
        };
        let entry = Entry {
            name: name.into(),
            title: title.into(),
            text: face
                .map_or(s(&command["description"]), |(_, face)| face.3)
                .into(),
            icon: face.map_or("terminal", |(_, face)| face.4),
            skill: false,
            definition: definition(command),
            input: reads(command),
        };
        // Plugins follow the first-party commands in catalog order.
        found.push((rank, face.map_or(KNOWN.len() + at, |(at, _)| at), entry));
    }
    let base = KNOWN.len() + commands.len();
    for (at, skill) in skills.iter().enumerate() {
        let name = s(&skill["name"]);
        // A command shadows a skill of the same name.
        if !name.to_lowercase().contains(&query) || find(commands, name).is_some() {
            continue;
        }
        let private = if skill["modelInvocable"] == false {
            "仅用户 · "
        } else {
            ""
        };
        let entry = Entry {
            name: name.into(),
            title: String::new(),
            text: format!("{private}{}", s(&skill["description"])),
            icon: "sparkles",
            skill: true,
            definition: definition(skill),
            input: true,
        };
        found.push((2, base + at, entry));
    }
    found.sort_by_key(|(rank, order, _)| (*rank, *order));
    found.into_iter().map(|(_, _, entry)| entry).collect()
}

/// A command that was sent. A session can run several at a time.
struct Sent {
    session: String,
    /// The line with the attachment that went along. A button writes none.
    draft: Option<Draft>,
    /// The command reads its line, which stays in the composer until the
    /// outcome is known.
    input: bool,
    /// The log of the session, which this client saves to a file.
    export: bool,
}

/// Something that a session has, as far as it is known.
#[derive(Default)]
struct Listed {
    /// `None` until it is known, and again when it changed.
    now: Option<Vec<Value>>,
    /// What an open menu shows while it is read again.
    before: Option<Vec<Value>>,
    loading: bool,
    /// It changed after the request that is still running.
    outdated: bool,
}
impl Listed {
    fn changed(&mut self, open: bool) {
        let before = self.now.take().or(self.before.take());
        self.before = before.filter(|_| open);
        self.outdated = self.loading;
    }
    fn shown(&self) -> Option<&[Value]> {
        self.now.as_deref().or(self.before.as_deref())
    }
    /// Whether it has to be requested.
    fn load(&mut self) -> bool {
        let load = self.now.is_none() && !self.loading;
        self.loading |= load;
        load
    }
    /// A reply is here. Tells whether it counts.
    fn replied(&mut self) -> bool {
        self.loading = false;
        !std::mem::take(&mut self.outdated)
    }
}

#[derive(Default)]
pub struct Slash {
    commands: Listed,
    skills: Listed,
    /// What the name in the composer stands for. It stays that until the user
    /// writes the name again, or picks another one.
    pub meant: Option<Meaning>,
    /// The highlighted entry. The first one when the user typed, or the one
    /// that they moved to. It can be gone, and then nothing is highlighted
    /// until the user decides again.
    selected: Option<Meaning>,
    /// It was gone once. Nobody chose it again, even if it is back.
    lost: bool,
    /// The text whose menu stays closed. The user closed it, or this line is
    /// complete. With the next change, the menu opens again.
    pub closed: String,
    /// A line that is sent once it is known what has its name.
    waiting: Option<Draft>,
    /// Plan mode is left once it is known what its command is.
    leaving: bool,
    /// Commands that have not finished, by the id of their request.
    running: HashMap<String, Sent>,
    /// Every command that a session has had. A line that names one stays a
    /// command when a plugin takes it away.
    seen: HashMap<String, Vec<Value>>,
    /// Sessions whose skills have been read.
    skilled: std::collections::HashSet<String>,
    /// Where the log of a session was saved, until the user writes there.
    pub saved: HashMap<String, String>,
    scroll: ScrollHandle,
}
impl Slash {
    /// Another session has other commands. What runs keeps running.
    pub fn reset(&mut self) {
        *self = Self {
            running: std::mem::take(&mut self.running),
            seen: std::mem::take(&mut self.seen),
            skilled: std::mem::take(&mut self.skilled),
            saved: std::mem::take(&mut self.saved),
            ..Self::default()
        };
    }
    fn listed(&mut self, session: &str, list: Vec<Value>) {
        let seen = self.seen.entry(session.to_owned()).or_default();
        for command in &list {
            // One that read a line takes more than one that does not.
            let same = |old: &Value| old["name"] == command["name"];
            if !seen.iter().any(|old| same(old) && reads(old)) {
                seen.retain(|old| !same(old));
                seen.push(command.clone());
            }
        }
        self.commands.now = Some(list);
    }
    /// Entries for a text that is only a name so far.
    fn entries(&self, text: &str) -> Vec<Entry> {
        let name = text.strip_prefix('/');
        let name = name.filter(|name| !name.contains(char::is_whitespace));
        let (Some(name), Some(commands)) = (name, self.commands.shown()) else {
            return Vec::new();
        };
        matches(commands, self.skills.shown().unwrap_or_default(), name)
    }
    fn seen(&self, session: &str) -> &[Value] {
        self.seen.get(session).map_or(&[], Vec::as_slice)
    }
    /// What the name in a text stands for, by what the menu shows. `None` while
    /// something can have it that is not known yet.
    fn find(&self, session: &str, text: &str) -> Option<Meaning> {
        let name = name(text)?;
        let seen = find(self.seen(session), name);
        let skills = self.skills.shown().unwrap_or_default();
        let what = match (look_up(self.commands.shown()?, skills, name), seen) {
            (What::Command(id, reads), _) => {
                What::Command(id, reads || seen.is_some_and(self::reads))
            }
            // It was taken away. What has the name now is only meant when it is
            // picked.
            (_, Some(seen)) => What::Command(definition(seen), reads(seen)),
            (What::Text, None) if self.skills.shown().is_none() => return None,
            (what, None) => what,
        };
        let name = name.into();
        Some(Meaning { name, what })
    }
    /// Whether something can have the name in a text that is not known yet.
    fn open(&self, text: &str) -> bool {
        name(text).is_some_and(|name| match &self.commands.now {
            Some(commands) => find(commands, name).is_none() && self.skills.now.is_none(),
            None => true,
        })
    }
    /// What is known about the name in a text that is in the composer.
    pub fn meant(&self, text: &str) -> Option<&Meaning> {
        let named = |meant: &&Meaning| name(text) == Some(&*meant.name);
        self.meant.as_ref().filter(named)
    }
    pub fn busy(&self, session: &str) -> bool {
        self.routing() || self.leaving || self.held(session)
    }
    /// A line was sent, but it is not certain yet where it goes.
    pub fn routing(&self) -> bool {
        self.waiting.is_some()
    }
    fn held(&self, session: &str) -> bool {
        let mut running = self.running.values();
        running.any(|sent| sent.session == session && sent.input)
    }
}

impl Desktop {
    /// Keep what was sent from here. By now, the composer may hold something
    /// else.
    pub fn not_sent(&mut self, sent: Draft, note: String, cx: &App) {
        self.keep(&self.session.clone(), Draft { note, ..sent }, cx);
    }
    /// Before another session opens. Its commands could differ, and a line
    /// must not run there.
    pub fn stop_routing(&mut self, cx: &App) {
        if let Some(sent) = self.slash.waiting.take() {
            self.not_sent(sent, "指令未发送，切换会话时还在读取指令列表".into(), cx);
        }
    }
    /// Nothing gets an answer any more. What was sent stays in its session.
    pub fn commands_disconnected(&mut self, reason: &str, cx: &App) {
        let waiting = self.slash.waiting.take();
        self.slash.leaving = false;
        let running = std::mem::take(&mut self.slash.running);
        if let Some(sent) = waiting {
            self.not_sent(sent, format!("{reason} · 指令未发送，已保留草稿"), cx);
        }
        for sent in running.into_values() {
            if let Some(draft) = sent.draft {
                let unknown = match sent.export {
                    true => "不确定日志是否已导出，请查看所选的位置",
                    false => UNKNOWN,
                };
                let note = format!("{reason} · {unknown}");
                self.keep(&sent.session, Draft { note, ..draft }, cx);
            }
        }
    }
    /// Commands and skills follow plugins and the preset of a session.
    pub fn commands_changed(&mut self, cx: &App) {
        let open = self.composer.read(cx).value().starts_with('/');
        self.slash.commands.changed(open);
        self.slash.skills.changed(open);
        if open {
            self.load_lists();
        }
    }
    fn load_lists(&mut self) {
        if self.session.is_empty() {
            return;
        }
        if self.slash.commands.load() {
            self.call("commands/list", json!({"agentId":self.session}));
        }
        if self.slash.skills.load() {
            self.call("skills/list", json!({"request":{"sessionId":self.session}}));
        }
    }
    pub fn commands_loaded(
        &mut self,
        result: anyhow::Result<Value>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.slash.commands.replied() {
            self.load_lists();
            return;
        }
        match result {
            Ok(list) => {
                let list = list.as_array().cloned().unwrap_or_default();
                self.slash.listed(&self.session, list);
                self.names_known(w, cx);
                if std::mem::take(&mut self.slash.leaving) {
                    self.leave_plan();
                }
            }
            Err(e) => {
                if let Some(sent) = self.slash.waiting.take() {
                    self.not_known(sent, "指令", &e, cx);
                }
                if std::mem::take(&mut self.slash.leaving) {
                    self.error = format!("无法读取指令列表，计划模式未关闭，请重试 · {e}");
                }
            }
        }
    }
    pub fn skills_loaded(
        &mut self,
        result: anyhow::Result<Value>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let list = skills(result);
        // That holds for a list that changed in the meantime as well.
        if list.is_ok() {
            self.slash.skilled.insert(self.session.clone());
        }
        if !self.slash.skills.replied() {
            self.load_lists();
            return;
        }
        match list {
            Ok(list) => {
                self.slash.skills.now = Some(list);
                self.names_known(w, cx);
            }
            Err(e) if self.slash.commands.now.is_some() => {
                if let Some(sent) = self.slash.waiting.take() {
                    // The name can be that of a skill by now, and the Harness
                    // goes by the name.
                    if self.slash.skilled.contains(&self.session) {
                        self.not_known(sent, "技能", &e, cx);
                    } else {
                        self.deliver(sent, w, cx);
                    }
                }
            }
            Err(_) => (),
        }
    }
    fn not_known(&mut self, sent: Draft, list: &str, e: &anyhow::Error, cx: &App) {
        let line: String = sent.text.trim().chars().take(500).collect();
        let note = format!("无法读取{list}列表，「{line}」未发送，请重试 · {e}");
        self.not_sent(sent, note, cx);
    }
    /// One of the lists is here, for the line in the composer and for the one
    /// that waits.
    fn names_known(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.name_written(cx);
        if let Some(sent) = self.slash.waiting.take() {
            self.submit(sent, w, cx);
        }
    }
    /// A name stands for what has it while it is written, or for the first
    /// one that is known.
    fn name_written(&mut self, cx: &App) {
        let text = self.composer.read(cx).value();
        if self.slash.meant(&text).is_none() {
            self.slash.meant = self.slash.find(&self.session, &text);
        }
        let mut entries = self.slash.entries(&text).into_iter();
        match &self.slash.selected {
            Some(at) if name(&text).is_some() => {
                self.slash.lost |= !entries.any(|entry| entry.meaning() == *at);
            }
            _ => {
                self.slash.selected = entries.next().map(|entry| entry.meaning());
                self.slash.lost = false;
            }
        }
    }
    pub fn slash_typed(&mut self, cx: &App) {
        self.slash.selected = None;
        self.name_written(cx);
        self.slash.saved.remove(&self.session);
        self.slash.scroll = ScrollHandle::new();
        let text = self.composer.read(cx).value();
        if self.slash.closed != text.as_ref() {
            self.slash.closed.clear();
        }
        if text.starts_with('/') && self.slash.commands.now.is_none() {
            self.load_lists();
        }
    }
    /// Entries of the open menu, or none when it is closed.
    fn slash_entries(&self, w: &Window, cx: &App) -> Vec<Entry> {
        let text = self.composer.read(cx).value();
        if self.slash.closed == text.as_ref()
            || self.session.is_empty()
            || self.blocked()
            || !self.composer.focus_handle(cx).is_focused(w)
        {
            return Vec::new();
        }
        self.slash.entries(&text)
    }
    /// What Enter is for when no card takes the place of the composer.
    pub fn draft_target(&self, w: &Window, cx: &App) -> Target {
        let entries = self.slash_entries(w, cx);
        if entries.is_empty() {
            return self.draft_shown();
        }
        let at = self.highlighted(&entries);
        Target::Menu(at.map(|at| entries[at].meaning()))
    }
    /// Surrounds the composer. An open menu takes the keys that would move the
    /// caret or send the message.
    pub fn slash_frame(&self, w: &Window, cx: &mut Context<Self>) -> Div {
        div()
            .relative()
            .capture_action(cx.listener(|this, _: &MoveUp, w, cx| this.slash_move(-1, w, cx)))
            .capture_action(cx.listener(|this, _: &MoveDown, w, cx| this.slash_move(1, w, cx)))
            .capture_action(cx.listener(|this, _: &Escape, w, cx| this.slash_close(w, cx)))
            .capture_action(cx.listener(|this, _: &IndentInline, w, cx| {
                if this.aim.seen {
                    this.slash_pick(false, w, cx);
                } else {
                    cx.stop_propagation();
                }
            }))
            .children(self.slash_menu(w, cx))
    }
    /// Enter takes the highlighted entry of an open menu, or sends the draft.
    /// With Ctrl or Cmd, it always sends that.
    pub fn draft_enter(&mut self, secondary: bool, w: &mut Window, cx: &mut Context<Self>) {
        if !self.aim.meant() {
            return;
        }
        if secondary || self.slash_entries(w, cx).is_empty() {
            self.send(w, cx);
        } else {
            self.slash_pick(true, w, cx);
        }
    }
    /// The entry that is highlighted, which Enter takes. The list can be read
    /// again while it is open.
    fn highlighted(&self, entries: &[Entry]) -> Option<usize> {
        let selected = self.slash.selected.as_ref().filter(|_| !self.slash.lost)?;
        entries
            .iter()
            .position(|entry| entry.meaning() == *selected)
    }
    fn slash_move(&mut self, by: isize, w: &Window, cx: &mut Context<Self>) {
        let entries = self.slash_entries(w, cx);
        if entries.is_empty() {
            return;
        }
        // Without a highlight, it starts at the near end.
        let at = self.highlighted(&entries).map(|at| at as isize);
        let at = at.unwrap_or(if by > 0 { -1 } else { 0 }) + by;
        let next = at.rem_euclid(entries.len() as isize) as usize;
        self.slash.selected = Some(entries[next].meaning());
        self.slash.lost = false;
        self.slash.scroll.scroll_to_item(next);
        cx.stop_propagation();
        cx.notify();
    }
    fn slash_close(&mut self, w: &Window, cx: &mut Context<Self>) {
        if !self.slash_entries(w, cx).is_empty() {
            self.slash.closed = self.composer.read(cx).value().to_string();
            cx.stop_propagation();
            cx.notify();
        }
    }
    /// Enter runs a command that reads nothing, Tab only completes its name.
    fn slash_pick(&mut self, run: bool, w: &mut Window, cx: &mut Context<Self>) {
        let entries = self.slash_entries(w, cx);
        if entries.is_empty() {
            return;
        }
        cx.stop_propagation();
        if let Some(at) = self.highlighted(&entries) {
            self.slash_take(entries[at].clone(), run, w, cx);
        }
    }
    fn slash_take(&mut self, entry: Entry, run: bool, w: &mut Window, cx: &mut Context<Self>) {
        let run = run && !entry.input;
        let text = format!("/{}{}", entry.name, if run { "" } else { " " });
        // The name means what was picked. The text before it is gone, and with
        // it the reason why that was not sent.
        if self.error == self.failed.note {
            self.error.clear();
        }
        self.failed = Draft::default();
        self.slash.meant = Some(entry.meaning());
        self.composer.update(cx, |input, cx| {
            // Inserting leaves the caret behind the text.
            input.set_value("", w, cx);
            input.insert(text, w, cx);
            input.focus(w, cx);
        });
        if run {
            self.send(w, cx);
        }
        cx.notify();
    }
    /// Send a message, or run the command it names.
    pub fn submit(&mut self, sent: Draft, w: &mut Window, cx: &mut Context<Self>) {
        if self.slash.open(&sent.text) {
            self.slash.waiting = Some(sent);
            self.load_lists();
        } else {
            self.deliver(sent, w, cx);
        }
    }
    /// A line only goes to what its name stood for when it was written. By now,
    /// or when it is sent again, something else can have the name.
    fn deliver(&mut self, mut sent: Draft, w: &mut Window, cx: &mut Context<Self>) {
        let commands = self.slash.commands.now.as_deref().unwrap_or_default();
        let mut route = route(commands, &sent.text, sent.file.is_some());
        let mut line = None;
        if let Some(name) = name(&sent.text) {
            let skills = self.slash.skills.now.as_deref().unwrap_or_default();
            let found = self.slash.find(&self.session, &sent.text);
            // From here on, it is what it is sent as.
            let found = || {
                found.unwrap_or(Meaning {
                    name: name.into(),
                    what: What::Text,
                })
            };
            let own = sent.meant.get_or_insert_with(found).of(&sent.text);
            let own = Line::new(sent.text.clone(), own);
            if let Err(reason) = own.check(commands, skills) {
                route = Route::Refused(reason);
            }
            line = Some(own);
        }
        let command = line.as_ref().is_some_and(Line::runs);
        sent.command.get_or_insert(command);
        // Its upload can take a while. What nobody knows now says nothing then.
        if let Some(file) = &mut sent.file {
            file.line = line.filter(|_| !self.slash.open(&sent.text));
        }
        match route {
            Route::Message => self.prompt(sent, cx),
            Route::Refused(reason) => self.not_sent(sent, reason, cx),
            Route::Access => {
                self.used_up(&self.session.clone(), &sent, w, cx);
                self.panel(Panel::Permissions, cx);
            }
            Route::Export => {
                self.used_up(&self.session.clone(), &sent, w, cx);
                self.pick_archive(sent, cx);
            }
            Route::Run { line, input } => {
                if !self.execute(&line, Some(sent.clone()), input) {
                    self.not_taken(sent, "指令未发送，已保留草稿", cx);
                } else if !input {
                    self.used_up(&self.session.clone(), &sent, w, cx);
                }
                self.wheel.clear();
                self.list.set_follow_mode(FollowMode::Tail);
            }
        }
    }
    /// `draft` is what the user wrote. With `input`, nothing else is sent until
    /// the command ended.
    fn execute(&mut self, line: &str, draft: Option<Draft>, input: bool) -> bool {
        let id = uuid::Uuid::new_v4().to_string();
        let args = json!({"agentId":self.session,"line":line,"submittedAttachments":[]});
        let file = draft.as_ref().and_then(|draft| draft.file.clone());
        let started = self.start(id.clone(), "commands/execute", args, file);
        if started {
            let session = self.session.clone();
            let sent = Sent {
                session,
                draft,
                input,
                export: false,
            };
            self.slash.running.insert(id, sent);
        }
        started
    }
    /// Send a request whose reply comes back with `subject`.
    pub fn start(
        &self,
        subject: String,
        method: &'static str,
        args: Value,
        file: Option<pictures::Attached>,
    ) -> bool {
        self.hand_over(Job::Long(subject, method, args, file))
    }
    fn hand_over(&self, job: Job) -> bool {
        self.jobs
            .as_ref()
            .is_some_and(|jobs| jobs.send(job).is_ok())
    }
    /// The conversation shows what a command did. Here only its line is kept
    /// or cleared.
    pub fn command_done(
        &mut self,
        id: &str,
        result: anyhow::Result<Value>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(sent) = self.slash.running.remove(id) else {
            return;
        };
        let problem = match &result {
            Err(e) if e.is::<harness::NotSent>() => Some(e.to_string()),
            Err(e) => Some(format!("无法确认指令结果，请查看会话记录 · {e}")),
            Ok(done) if done.is_null() => Some("当前会话没有这条指令".into()),
            // The line can be corrected, and the attachment is not used up.
            Ok(done) if done["result"]["kind"] == "error" => {
                Some(s(&done["result"]["text"]).to_owned())
            }
            Ok(_) => None,
        };
        let (session, draft, input) = (sent.session, sent.draft, sent.input);
        let Some(sent) = draft else {
            // The button is still there, and shows what is on.
            if let Some(note) = problem
                && session == self.session
            {
                self.error = note;
            }
            return;
        };
        if let Some(note) = problem {
            self.keep(&session, Draft { note, ..sent }, cx);
        } else if input {
            self.used_up(&session, &sent, w, cx);
        }
    }
    fn pick_archive(&mut self, sent: Draft, cx: &mut Context<Self>) {
        let session = self.session.clone();
        let folder = std::env::home_dir().unwrap_or_default();
        let downloads = folder.join("Downloads");
        let folder = if downloads.is_dir() {
            downloads
        } else {
            folder
        };
        let name = format!("dsh-session-{session}.zip");
        let path = cx.prompt_for_new_path(&folder, Some(&name));
        cx.spawn(async move |view, cx| {
            // Without an answer, there was no dialog.
            let path = path.await.unwrap_or_else(|e| Err(e.into()));
            let place = cx.background_spawn(async move { path?.map(Place::choose).transpose() });
            let place = place.await;
            let _ = view.update(cx, |this, cx| this.archive_chosen(session, sent, place, cx));
        })
        .detach();
    }
    /// The dialog is gone. To close it is to give up, which needs no reason.
    /// By now, another session can be open.
    pub fn archive_chosen(
        &mut self,
        session: String,
        sent: Draft,
        place: anyhow::Result<Option<Place>>,
        cx: &mut Context<Self>,
    ) {
        let id = uuid::Uuid::new_v4().to_string();
        let problem = match place {
            Ok(None) => return,
            Ok(Some(place)) => {
                let job = Job::Export(id.clone(), session.clone(), place);
                (!self.hand_over(job)).then(|| anyhow::anyhow!("未连接 Harness"))
            }
            Err(e) => Some(e),
        };
        let sent = Sent {
            session,
            draft: Some(sent),
            input: false,
            export: true,
        };
        self.slash.running.insert(id.clone(), sent);
        if let Some(e) = problem {
            self.archive_saved(&id, Err(e), cx);
        }
        cx.notify();
    }
    pub fn archive_saved(&mut self, id: &str, result: anyhow::Result<Value>, cx: &App) {
        let Some(sent) = self.slash.running.remove(id) else {
            return;
        };
        match result {
            Ok(saved) => {
                let path = s(&saved["path"]).to_owned();
                self.slash.saved.insert(sent.session, path);
            }
            Err(e) => {
                let note = format!("会话日志未导出 · {e}");
                let draft = sent.draft.unwrap_or_default();
                self.keep(&sent.session, Draft { note, ..draft }, cx);
            }
        }
    }
    fn slash_menu(&self, w: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let entries = self.slash_entries(w, cx);
        if entries.is_empty() {
            return None;
        }
        let selected = self.highlighted(&entries);
        let rows = entries.into_iter().enumerate().map(|(i, entry)| {
            let name = format!("/{}", entry.name);
            row()
                .id(SharedString::from(format!("{:?}", entry.meaning())))
                .mark(format!("slash-{}", entry.name))
                .h(px(34.))
                .flex_shrink_0()
                .px_2()
                .gap_2()
                .rounded_md()
                .cursor_pointer()
                .when(Some(i) == selected, |x| {
                    x.bg(rgb(TINT)).mark(format!("highlight-{}", entry.name))
                })
                .hover(|x| x.bg(rgb(PAPER)))
                .child(icon(entry.icon).size(px(14.)).text_color(rgb(MUTED)))
                .child(div().flex_shrink_0().text_size(px(13.)).child(name))
                .when(!entry.title.is_empty(), |x| {
                    x.child(small(entry.title.clone()).flex_shrink_0())
                })
                .child(small(entry.text.clone()).flex_1().min_w_0())
                .when(entry.skill, |x| x.child(small("技能").flex_shrink_0()))
                .on_click(cx.listener(move |this, _, w, cx| {
                    this.slash_take(entry.clone(), true, w, cx);
                }))
        });
        let menu = col()
            .id("slash-menu")
            .w_full()
            .max_h(px(300.))
            .overflow_y_scroll()
            .track_scroll(&self.slash.scroll)
            .occlude()
            .p_1()
            .rounded(px(12.))
            .border_1()
            .border_color(rgb(LINE_COLOR))
            .bg(white())
            .shadow_lg()
            .children(rows);
        let above = div()
            .absolute()
            .left_0()
            .right_0()
            .bottom(relative(1.))
            .mb_2()
            .child(menu);
        Some(deferred(above).into_any_element())
    }
    /// How an export ended, what the command in the draft reads, or that an
    /// export is not done yet.
    pub fn slash_hint(&self, cx: &App) -> Option<Div> {
        let mut running = self.slash.running.values();
        let exporting = running.any(|sent| sent.export && sent.session == self.session);
        let saved = self.slash.saved.get(&self.session);
        let line = saved
            .map(|path| format!("会话日志已导出到 {path}"))
            .or_else(|| self.command_hint(cx))
            .or_else(|| exporting.then(|| "正在导出会话日志…".into()))?;
        Some(small(line.clone()).mark(format!("text {line}")))
    }
    fn command_hint(&self, cx: &App) -> Option<String> {
        let text = self.composer.read(cx).value();
        let (name, _) = split(&text)?;
        if !text.contains(char::is_whitespace) {
            return None;
        }
        let command = find(self.slash.commands.now.as_ref()?, name)?;
        let hint = command["input"]["hint"].as_str()?;
        let about = known(command).map_or(s(&command["description"]), |at| KNOWN[at].3);
        Some(format!("/{name} {hint} · {about}"))
    }
    /// Plan mode is easy to forget, and changes what a message does.
    pub fn plan_chip(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.session.is_empty() || !self.planning {
            return None;
        }
        let session = self.session.clone();
        let chip = button("plan-mode", "list-todo", "计划")
            .id(SharedString::from(format!("plan-mode {session}")))
            .mark("plan-mode")
            .text_size(px(13.))
            .gap_1()
            .bg(rgb(0xeef3ff))
            .text_color(rgb(BLUE))
            .child(icon("x").size(px(11.)).text_color(rgb(BLUE)))
            .on_click(once(cx.listener(move |this, _, _, cx| {
                // Another one can be open by now.
                if this.session == session {
                    // What was said about the last try, but not about the draft.
                    if this.error != this.failed.note {
                        this.error.clear();
                    }
                    this.leave_plan();
                    cx.notify();
                }
            })));
        Some(chip.into_any_element())
    }
    /// A command does that, and another plugin can have its name. Nothing else
    /// is sent in between, as if the user had written it.
    fn leave_plan(&mut self) {
        if self.slash.commands.now.is_none() && self.jobs.is_some() {
            self.slash.leaving = true;
            self.load_lists();
            return;
        }
        let commands = self.slash.commands.now.as_deref().unwrap_or_default();
        let plan = find(commands, "plan").map(|plan| known(plan).map(|at| KNOWN[at].0));
        let own = plan == Some(Some("plan-mode"));
        let problem = if own && self.execute("/plan off", None, true) {
            return;
        } else if own || self.jobs.is_none() {
            "未连接 Harness"
        } else if plan.is_some() {
            "「/plan」现在是另一个插件的指令，没有执行"
        } else {
            "当前会话没有「/plan」指令"
        };
        self.error = format!("{problem}，计划模式未关闭");
    }
}

#[cfg(test)]
mod tests {
    use super::{Route, matches, route};
    use serde_json::{Value, json};

    fn commands() -> Vec<Value> {
        let first = |id: &str, name: &str, input: Value| json!({"definitionId":format!("@deepseek-ai/dsh-{id}"),"name":name,"description":"en","input":input});
        vec![
            first("command-compact", "compact", Value::Null),
            first("session-log-export", "export", Value::Null),
            json!({"name":"greet","description":"问候","input":{"hint":"<名字>"}}),
            first(
                "permission-presets",
                "permission",
                json!({"hint":"<preset>"}),
            ),
            first(
                "plan-mode",
                "plan",
                json!({"hint":"[off|message]","attachments":true}),
            ),
        ]
    }
    fn run(line: &str, input: bool) -> Route {
        Route::Run {
            line: line.into(),
            input,
        }
    }
    #[test]
    fn a_command_is_never_sent_as_a_message() {
        let send = |text: &str| route(&commands(), text, false);
        assert_eq!(send("/greet 世界"), run("/greet 世界", true));
        assert_eq!(send("  /compact \n"), run("/compact", false));
        assert_eq!(send("/计划 先看代码"), run("/plan 先看代码", true));
        assert_eq!(send("/export"), Route::Export);
        assert_eq!(
            (send("/权限"), send("/permission")),
            (Route::Access, Route::Access)
        );
        assert_eq!(
            send("/permission read-only"),
            run("/permission read-only", true)
        );
        // A plain space ends the name, also where an input method wrote a wide
        // one. The text after it stays the same.
        for space in [" ", "\u{3000}", "\u{a0}", "\n"] {
            let text = format!("/计划{space}第一行\n第二行\u{3000}末尾");
            let line = "/plan 第一行\n第二行\u{3000}末尾";
            assert_eq!(send(&text), run(line, true), "{space:?}");
        }
    }
    #[test]
    fn other_text_stays_a_message() {
        for text in [
            "你好",
            "/usr/bin 是什么",
            "/",
            "看 /plan",
            "/greeting",
            "/office 做个表",
            "/compact 今天",
        ] {
            assert_eq!(route(&commands(), text, false), Route::Message, "{text}");
        }
        // An alias only names the first-party command.
        let other = [json!({"name":"plan2","description":"x"})];
        assert_eq!(route(&other, "/计划", false), Route::Message);
    }
    #[test]
    fn attachments_need_a_command_that_reads_them() {
        assert_eq!(
            route(&commands(), "/plan 看图", true),
            run("/plan 看图", true)
        );
        for text in ["/greet a", "/compact", "/export", "/permission"] {
            let Route::Refused(reason) = route(&commands(), text, true) else {
                panic!("{text}");
            };
            assert!(reason.contains("附件"));
        }
        assert_eq!(route(&commands(), "/office 看图", true), Route::Message);
    }
    #[test]
    fn the_menu_lists_commands_before_skills() {
        let skills = [
            json!({"name":"office","description":"表格","modelInvocable":true}),
            json!({"name":"plan","description":"同名"}),
            json!({"name":"deploy","description":"发布","modelInvocable":false}),
        ];
        let names = |query: &str| {
            let list = matches(&commands(), &skills, query);
            list.into_iter().map(|entry| entry.name).collect::<Vec<_>>()
        };
        assert_eq!(
            names(""),
            [
                "plan",
                "compact",
                "permission",
                "export",
                "greet",
                "office",
                "deploy"
            ]
        );
        assert_eq!(
            names("P"),
            ["plan", "permission", "compact", "export", "deploy"]
        );
        assert_eq!(names("计"), ["plan"]);
        assert_eq!(names("日志"), ["export"]);
        assert_eq!(names("usr/bin"), Vec::<String>::new());
        let private = &matches(&commands(), &skills, "deploy")[0];
        assert!(private.text.starts_with("仅用户"));
        // Only commands that read nothing run at once.
        let input = |name: &str| matches(&commands(), &skills, name)[0].input;
        assert!(!input("compact") && input("greet") && input("office"));
    }
}
