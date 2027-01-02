//! One tool call, joined from the records that announce, start, approve and
//! settle it. Chat and the trace draw the same state.
use crate::{
    sheet::visible,
    timeline::{clip, s},
};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    #[default]
    Running,
    Done,
    Failed,
    Interrupted,
}

/// A durable image reference. The bytes are fetched when a row draws it.
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    pub id: Arc<str>,
    pub reference: Arc<Value>,
    pub name: String,
    pub width: f32,
    pub height: f32,
}
impl Picture {
    pub fn read(block: &Value) -> Option<Self> {
        let reference = &block["attachment"];
        Some(Self {
            id: reference["attachmentId"].as_str()?.into(),
            name: s(&reference["name"]).into(),
            width: reference["width"].as_f64().unwrap_or(1.).max(1.) as f32,
            height: reference["height"].as_f64().unwrap_or(1.).max(1.) as f32,
            reference: Arc::new(reference.clone()),
        })
    }
}

#[derive(Clone, Debug, Default)]
pub struct Call {
    pub id: Arc<str>,
    pub name: String,
    /// Arguments exactly as the model wrote them.
    pub raw: Arc<str>,
    /// Whether the call itself was read. Other records name it, but not what
    /// it does. Its arguments can be empty.
    pub known: bool,
    /// Short description of what the call works on.
    pub target: String,
    pub parent: Option<Arc<str>>,
    pub children: Vec<Arc<str>>,
    pub turn: u64,
    pub step: u64,
    pub started: Option<u64>,
    pub ended: Option<u64>,
    pub status: Status,
    pub output: Arc<str>,
    /// What came back under this id, by record. A later call can have the same
    /// one.
    pub results: Vec<(u64, Arc<str>)>,
    pub pictures: Vec<Picture>,
    pub meta: Option<Arc<Value>>,
    pub error: String,
    /// Another call with the same id has started. What is known can be about
    /// either.
    pub shared: bool,
    /// Why the call asked for approval, and the recorded outcome.
    pub reason: String,
    pub decision: String,
}

fn target(name: &str, raw: &str) -> String {
    let Ok(args) = serde_json::from_str::<Value>(raw) else {
        return String::new();
    };
    let keys: &[&str] = match name {
        "bash" | "pwsh" | "run_code" | "cua_run_code" => &["description", "command", "code"],
        "read" | "write" | "edit" | "read_image" | "str_replace_editor" => &["file_path", "path"],
        "grep" | "glob" => &["pattern"],
        "web_search" => &["query"],
        "web_fetch" => &["url"],
        "skill" => &["name"],
        "job_kill" | "job_output" => &["job_id"],
        _ => &[
            "description",
            "title",
            "name",
            "query",
            "path",
            "file_path",
            "url",
            "command",
            "objective",
            "action",
            "message",
            "id",
        ],
    };
    let text = keys
        .iter()
        .map(|key| s(&args[*key]))
        .find(|text| !text.trim().is_empty());
    let text = match (name, text) {
        ("ask_user_question", _) => s(&args["questions"][0]["question"]),
        ("exit_plan_mode", _) => s(&args["plan"]).trim_start_matches(['#', ' ']),
        ("apply_patch", _) => s(&args["input"])
            .lines()
            .find_map(|line| {
                ["*** Update File: ", "*** Add File: ", "*** Delete File: "]
                    .iter()
                    .find_map(|prefix| line.strip_prefix(prefix))
            })
            .unwrap_or_default(),
        (_, text) => text.unwrap_or_default(),
    };
    clip(&visible(text), 160)
}

fn text_of(content: &Value) -> String {
    content
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| block["type"] != "image")
        .map(|block| s(&block["text"]))
        .collect::<Vec<_>>()
        .join("\n")
}

impl Call {
    pub fn new(id: &str, name: &str, raw: &str, turn: u64, step: u64) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            raw: raw.into(),
            known: true,
            target: target(name, raw),
            turn,
            step,
            ..Self::default()
        }
    }
    /// What a record knows that only names the call.
    fn named(id: &str, name: &str, turn: u64, step: u64) -> Self {
        Self {
            known: false,
            ..Self::new(id, name, "", turn, step)
        }
    }
    fn settle(&mut self, data: &Value, content: &Value, failed: bool, time: Option<u64>) {
        self.ended = time;
        self.status = if failed { Status::Failed } else { Status::Done };
        self.output = text_of(content).into();
        self.pictures = content
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Picture::read)
            .collect();
        if !data["meta"].is_null() {
            self.meta = Some(Arc::new(data["meta"].clone()));
        }
        self.error = match (s(&data["error"]["name"]), s(&data["error"]["code"])) {
            ("", code) => code.into(),
            (name, "") => name.into(),
            (name, code) => format!("{name} · {code}"),
        };
    }
    /// The part of a call that one record knows. Merge it into [`Calls`].
    pub fn read(e: &Value) -> Option<Self> {
        let d = &e["data"];
        let (turn, step) = (number(&d["turn"]), number(&d["step"]));
        let time = e["time"].as_u64();
        let returned = |call: &Self| vec![(number(&e["seq"]), call.output.clone())];
        match s(&e["type"]) {
            "tool/call" => {
                let mut call = Self::new(
                    d["callId"].as_str()?,
                    s(&d["name"]),
                    s(&d["arguments"]),
                    turn,
                    step,
                );
                call.started = time;
                Some(call)
            }
            "tool/result" => {
                let message = &d["message"];
                let id = message["toolCallId"]
                    .as_str()
                    .or_else(|| message["source"]["callId"].as_str())?;
                let mut call = Self::named(id, "", turn, step);
                call.settle(d, &message["content"], message["isError"] == true, time);
                call.results = returned(&call);
                Some(call)
            }
            kind @ ("tool/ptc-dispatch-start" | "tool/ptc-dispatch") => {
                let mut call = Self::new(
                    d["subCallId"].as_str()?,
                    s(&d["name"]),
                    &d["arguments"].to_string(),
                    turn,
                    step,
                );
                call.parent = Some(d["parentCallId"].as_str()?.into());
                if kind == "tool/ptc-dispatch" {
                    call.settle(d, &d["content"], d["isError"] == true, time);
                    call.results = returned(&call);
                } else {
                    call.started = time;
                }
                Some(call)
            }
            "approval/asked" => {
                let mut call = Self::named(d["callId"].as_str()?, s(&d["toolName"]), turn, step);
                call.reason = s(&d["reason"]).into();
                call.decision = "asked".into();
                Some(call)
            }
            _ => None,
        }
    }
    fn merge(&mut self, other: Self) {
        // A message names all of its calls before the first one starts. The
        // same record can also be read twice.
        let starts = self.known && other.started.is_some();
        let same = (&self.name, &self.raw) == (&other.name, &other.raw);
        self.shared |= other.shared || (starts && !same);
        // An approval says for which tool it asks. The call itself is certain.
        if self.name.is_empty() || (other.known && !self.known) {
            self.name = other.name;
        }
        if self.raw.is_empty() {
            self.raw = other.raw;
        }
        self.known |= other.known;
        if self.target.is_empty() {
            self.target = target(&self.name, &self.raw);
        }
        self.parent = self.parent.take().or(other.parent);
        for child in other.children {
            if !self.children.contains(&child) {
                self.children.push(child);
            }
        }
        self.turn = self.turn.max(other.turn);
        self.step = self.step.max(other.step);
        self.started = self.started.or(other.started);
        // An older page comes later.
        self.results.extend(other.results);
        self.results.sort_by_key(|(seq, _)| *seq);
        if other.status != Status::Running && self.ended.is_none() {
            self.ended = other.ended;
            self.status = other.status;
            self.output = other.output;
            self.pictures = other.pictures;
            self.meta = other.meta;
            self.error = other.error;
        }
        if self.reason.is_empty() {
            self.reason = other.reason;
        }
        if self.decision.is_empty() || (self.decision == "asked" && !other.decision.is_empty()) {
            self.decision = other.decision;
        }
    }
    /// The file a call works on, never shortened. Two files can get the same
    /// change.
    pub fn subject(&self) -> String {
        let args: Value = serde_json::from_str(&self.raw).unwrap_or_default();
        let path = ["file_path", "path"].map(|key| s(&args[key]).to_owned());
        let path = path.into_iter().find(|path| !path.is_empty());
        path.unwrap_or_else(|| self.target.clone())
    }
    pub fn millis(&self) -> Option<u64> {
        Some(self.ended?.saturating_sub(self.started?))
    }
    /// The marker the shell tools append for the model.
    pub fn exit_code(&self) -> Option<i64> {
        let line = self.output.trim_end().rsplit('\n').next()?;
        line.strip_prefix("[exit code: ")?
            .strip_suffix(']')?
            .parse()
            .ok()
    }
    /// Verbs of dsh web, with the icon drawn beside them.
    pub fn verb(&self) -> (&'static str, &str) {
        match self.name.as_str() {
            "bash" | "pwsh" => ("square-terminal", "运行命令"),
            "run_code" | "cua_run_code" => ("code", "运行代码"),
            "read" => ("file-text", "读取文件"),
            "read_image" => ("image", "读取图片"),
            "write" => ("file-plus", "写入文件"),
            "edit" | "apply_patch" | "str_replace_editor" => ("file-pen", "编辑文件"),
            "grep" | "glob" => ("search", "搜索代码"),
            "web_search" => ("globe", "搜索网页"),
            "web_fetch" => ("globe", "访问网页"),
            "todo_write" => ("list-todo", "更新计划"),
            "ask_user_question" => ("circle-question-mark", "提问"),
            "exit_plan_mode" => ("clipboard-list", "提交计划"),
            "subagent" | "subagent_fork" => ("bot", "子智能体"),
            "skill" => ("book-open", "使用技能"),
            "job_list" | "job_output" | "job_kill" => ("activity", "后台任务"),
            "schedule_create" | "schedule_edit" | "schedule_list" | "schedule_view" => {
                ("clock", "自动化任务")
            }
            "present" => ("package", "交付文件"),
            "" => ("wrench", "工具调用"),
            name => ("wrench", name),
        }
    }
}

pub fn number(v: &Value) -> u64 {
    v.as_u64().unwrap_or(0)
}

/// Calls by id. A page can start between a call and its result, so either
/// half may arrive first.
#[derive(Default, Debug)]
pub struct Calls {
    items: HashMap<Arc<str>, Arc<Call>>,
    running: HashSet<Arc<str>>,
    /// `approval/decided` names the question, not the call. Either record
    /// may be on a page that is not loaded yet.
    asked: HashMap<String, Arc<str>>,
    decided: HashMap<String, String>,
}
impl Calls {
    pub fn get(&self, id: &str) -> Option<&Arc<Call>> {
        self.items.get(id)
    }
    /// The outermost call that draws `id`.
    pub fn root(&self, id: &Arc<str>) -> Arc<str> {
        let mut id = id.clone();
        for _ in 0..64 {
            match self.get(&id).and_then(|call| call.parent.clone()) {
                Some(parent) => id = parent,
                None => break,
            }
        }
        id
    }
    pub fn merge(&mut self, call: Call) {
        let id = call.id.clone();
        if let Some(parent) = &call.parent {
            let entry = self.items.entry(parent.clone()).or_insert_with(|| {
                Arc::new(Call {
                    id: parent.clone(),
                    ..Call::default()
                })
            });
            if !entry.children.contains(&id) {
                Arc::make_mut(entry).children.push(id.clone());
            }
        }
        match self.items.get_mut(&id) {
            Some(existing) => Arc::make_mut(existing).merge(call),
            None => {
                self.items.insert(id.clone(), Arc::new(call));
            }
        }
        if self.items[&id].status == Status::Running {
            self.running.insert(id);
        } else {
            self.running.remove(&id);
        }
    }
    pub fn absorb(&mut self, other: Self) {
        for call in other.items.into_values() {
            self.merge(Arc::unwrap_or_clone(call));
        }
        self.asked.extend(other.asked);
        self.decided.extend(other.decided);
        let open: Vec<_> = self.decided.keys().cloned().collect();
        for question in open {
            self.decide(&question);
        }
    }
    /// How many questions about this call are not decided.
    pub fn open_questions(&self, call: &str) -> usize {
        self.asked.values().filter(|id| ***id == *call).count()
    }
    fn decide(&mut self, question: &str) -> Option<Arc<str>> {
        let id = self.asked.get(question)?.clone();
        let mut call = Call::named(&id, "", 0, 0);
        call.decision = self.decided.remove(question)?;
        self.asked.remove(question);
        self.merge(call);
        Some(id)
    }
    /// Apply one record. Returns the call it changed.
    pub fn apply(&mut self, e: &Value) -> Option<Arc<str>> {
        let d = &e["data"];
        if e["type"] == "approval/decided" {
            let question = s(&d["id"]);
            self.decided
                .insert(question.into(), s(&d["outcome"]).into());
            return self.decide(question);
        }
        let call = Call::read(e)?;
        let id = call.id.clone();
        if e["type"] == "approval/asked" {
            self.asked.insert(s(&d["id"]).into(), id.clone());
        }
        self.merge(call);
        Some(id)
    }
    /// A finished turn leaves nothing running. Returns what it cut short.
    pub fn interrupt(&mut self, turn: u64, time: Option<u64>) -> Vec<Arc<str>> {
        let ids: Vec<_> = self
            .running
            .iter()
            .filter(|id| self.items[*id].turn <= turn)
            .cloned()
            .collect();
        ids.iter().for_each(|id| self.stop(id, time));
        ids
    }
    fn stop(&mut self, id: &Arc<str>, time: Option<u64>) {
        self.running.remove(id);
        let call = Arc::make_mut(self.items.get_mut(id).unwrap());
        call.status = Status::Interrupted;
        call.ended = time;
    }
    /// The same for the calls of an older page. Their turn can have ended on a
    /// newer one.
    pub fn interrupt_ended(&mut self, ended: impl Fn(u64) -> Option<u64>) {
        let late = self.running.iter().filter_map(|id| {
            let root = self.items.get(&self.root(id))?;
            Some((id.clone(), ended(root.turn)?))
        });
        for (id, time) in late.collect::<Vec<_>>() {
            self.stop(&id, Some(time));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn call(id: &str, name: &str, args: Value) -> Value {
        json!({"type":"tool/call","seq":1,"time":1000,"data":{"turn":1,"step":2,"callId":id,"name":name,"arguments":args.to_string()}})
    }
    fn result(id: &str, text: &str, failed: bool) -> Value {
        json!({"type":"tool/result","seq":2,"time":1250,"data":{"turn":1,"step":2,"message":{
            "toolCallId":id,"isError":failed,"content":[{"type":"text","text":text}]}}})
    }
    #[test]
    fn a_subject_is_never_shortened() {
        let path = format!("/{}main.rs", "deep/".repeat(60));
        let edit = Call::new("a", "edit", &json!({"file_path":path}).to_string(), 1, 1);
        assert_eq!(edit.subject(), path);
        assert!(edit.target.len() < path.len());
        let run = json!({"command":"ls","description":"列出文件"}).to_string();
        assert_eq!(Call::new("a", "bash", &run, 1, 1).subject(), "列出文件");
    }
    #[test]
    fn either_half_may_arrive_first() {
        let (start, end) = (
            call(
                "a",
                "bash",
                json!({"command":"ls","description":"列出文件"}),
            ),
            result("a", "x\n[exit code: 3]", false),
        );
        for order in [[&start, &end], [&end, &start]] {
            let mut calls = Calls::default();
            for event in order {
                assert_eq!(calls.apply(event).as_deref(), Some("a"));
            }
            let call = calls.get("a").unwrap();
            assert_eq!(call.status, Status::Done);
            assert_eq!(
                (call.name.as_str(), call.target.as_str()),
                ("bash", "列出文件")
            );
            assert_eq!((call.millis(), call.exit_code()), (Some(250), Some(3)));
            assert!(calls.interrupt(1, None).is_empty());
        }
    }
    #[test]
    fn nested_calls_and_approvals_belong_to_their_root() {
        let mut calls = Calls::default();
        calls.apply(&call("root", "run_code", json!({"code":"x"})));
        for (kind, extra) in [
            ("tool/ptc-dispatch-start", json!({})),
            (
                "tool/ptc-dispatch",
                json!({"content":[],"isError":true,"error":{"name":"Denied","code":"DENIED"}}),
            ),
        ] {
            let mut data = json!({"rootCallId":"root","parentCallId":"root","subCallId":"child","name":"read","arguments":{"file_path":"/a.rs"}});
            data.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            calls.apply(&json!({"type":kind,"time":1,"data":data}));
        }
        let id: Arc<str> = "child".into();
        assert_eq!(calls.root(&id).as_ref(), "root");
        assert_eq!(calls.get("root").unwrap().children, [id]);
        let child = calls.get("child").unwrap();
        assert_eq!(
            (child.status, child.error.as_str()),
            (Status::Failed, "Denied · DENIED")
        );

        calls.apply(&json!({"type":"approval/asked","data":{"id":"q","callId":"root","toolName":"run_code","reason":"写入"}}));
        assert_eq!(calls.get("root").unwrap().decision, "asked");
        calls.apply(&json!({"type":"approval/decided","data":{"id":"q","outcome":"rejected"}}));
        let root = calls.get("root").unwrap();
        assert_eq!(
            (root.reason.as_str(), root.decision.as_str()),
            ("写入", "rejected")
        );
        assert_eq!(root.status, Status::Running);

        // The question is on an older page than its outcome.
        let mut newer = Calls::default();
        newer
            .apply(&json!({"type":"approval/decided","data":{"id":"q2","outcome":"allowed-once"}}));
        let mut older = Calls::default();
        older.apply(
            &json!({"type":"approval/asked","data":{"id":"q2","callId":"x","toolName":"bash"}}),
        );
        newer.absorb(older);
        assert_eq!(newer.get("x").unwrap().decision, "allowed-once");
    }
    /// An approval says for which tool it asks, and can be read before the call.
    #[test]
    fn a_call_has_its_own_name() {
        let asked =
            json!({"type":"approval/asked","data":{"id":"q","callId":"a","toolName":"other"}});
        let start = call("a", "bash", json!({"command":"ls"}));
        for order in [[&asked, &start], [&start, &asked]] {
            let mut calls = Calls::default();
            for event in order {
                calls.apply(event);
            }
            let call = calls.get("a").unwrap();
            assert_eq!((&*call.name, &*call.target), ("bash", "ls"));
        }
    }
    /// A model can give two calls the same id. Each can be on another page.
    #[test]
    fn two_calls_can_share_an_id() {
        let asked =
            json!({"type":"approval/asked","data":{"id":"q","callId":"a","toolName":"bash"}});
        let [one, other] = ["ls", "rm"].map(|run| call("a", "bash", json!({"command":run})));
        for (older, newer, shared) in [
            (vec![&one], vec![&one], false),
            (vec![&one], vec![&asked], false),
            (vec![&one], vec![&other], true),
            (vec![&one, &other], vec![&asked], true),
        ] {
            let [older, mut newer] = [older, newer].map(|events| {
                let mut calls = Calls::default();
                for event in events {
                    calls.apply(event);
                }
                calls
            });
            newer.absorb(older);
            assert_eq!(newer.get("a").unwrap().shared, shared);
        }
    }
    #[test]
    fn a_finished_turn_interrupts_only_its_own_calls() {
        let mut calls = Calls::default();
        calls.apply(&call("a", "bash", json!({})));
        let mut later = call("b", "bash", json!({}));
        later["data"]["turn"] = json!(2);
        calls.apply(&later);
        assert_eq!(calls.interrupt(1, Some(9)), ["a".into()]);
        assert_eq!(calls.get("a").unwrap().status, Status::Interrupted);
        assert_eq!(calls.get("b").unwrap().status, Status::Running);
    }
    #[test]
    fn targets_are_short_and_survive_broken_arguments() {
        let name = |name: &str, args: Value| target(name, &args.to_string());
        assert_eq!(
            name("edit", json!({"file_path":"/w/main.rs"})),
            "/w/main.rs"
        );
        assert_eq!(
            name("exit_plan_mode", json!({"plan":"# 终端\n\n正文"})),
            "终端"
        );
        assert_eq!(
            name(
                "ask_user_question",
                json!({"questions":[{"question":"选哪个？"}]})
            ),
            "选哪个？"
        );
        assert_eq!(
            name(
                "apply_patch",
                json!({"input":"*** Begin Patch\n*** Update File: a.rs\n"})
            ),
            "a.rs"
        );
        assert!(name("bash", json!({"command":"中".repeat(9000)})).len() < 200);
        let odd = json!({"command":"\u{200b}ls \u{202e}a"});
        assert_eq!(name("bash", odd), r"\u{200b}ls \u{202e}a");
        assert_eq!(target("bash", "{\"command\":"), "");
    }
}
