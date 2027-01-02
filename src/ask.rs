//! Decisions a running session waits for: questions, plan reviews and
//! consent. The rules for an answer follow dsh web, so both clients send the
//! same reply for the same clicks.
use crate::{sheet::visible, timeline::s};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    /// Text on screen and in the answer, without the recommendation suffix.
    pub label: String,
    pub description: String,
    pub recommended: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Question {
    pub id: String,
    pub header: String,
    pub text: String,
    pub detail: String,
    pub choices: Vec<Choice>,
    pub multiple: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Draft {
    pub selected: Vec<usize>,
    pub custom: String,
    pub skipped: bool,
}
impl Draft {
    fn answered(&self) -> bool {
        !self.selected.is_empty() || !self.custom.trim().is_empty()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Form {
    Questions,
    /// `approve` is the label that accepts the plan in `detail`.
    Plan {
        approve: String,
    },
    /// A fixed permission decision, for example access to an application.
    Consent {
        approve: String,
        reject: String,
        remember: Option<(String, String)>,
        subject: String,
    },
}

/// Who ends the wait, and when.
#[derive(Clone, Debug, PartialEq)]
pub enum Wait {
    None,
    /// The session continues without an answer when this client says so.
    Continue(Instant),
    /// The Harness rejects the request on its own.
    Reject(Instant),
    Held,
}

#[derive(Clone, Debug)]
pub struct Ask {
    /// Pending event of the Harness. Without one the session has continued,
    /// and the answer goes to the tool call instead.
    pub event: Option<String>,
    pub agent: String,
    pub call: String,
    /// The last record of the session at a time when this was asked already,
    /// and not answered from here. Its result comes after that.
    pub since: Option<u64>,
    /// How many questions of this call had an answer before. A later call can
    /// have the same id, and ask the same.
    pub number: usize,
    /// Handle of a deadline that the Harness enforces.
    pub timeout: String,
    pub timed: bool,
    pub form: Form,
    pub questions: Vec<Question>,
    pub drafts: Vec<Draft>,
    pub index: usize,
    pub wait: Wait,
    /// The user has started to answer.
    pub engaged: bool,
    /// The Harness was asked to wait and has not replied yet.
    pub holding: bool,
    /// An answer was sent, and nobody knows yet what became of it.
    pub busy: bool,
    /// The question ended while an answer was on its way.
    pub over: bool,
    pub folded: bool,
    pub remember: bool,
    pub error: String,
    /// The number of the draft that keeps its text while the connection is
    /// lost.
    pub copy: Option<Uuid>,
}

fn local(v: &Value) -> Option<&str> {
    v["zh"].as_str().or_else(|| v["en"].as_str())
}
/// A text that is only shown, and not sent back.
fn shown(v: &Value) -> String {
    visible(s(v)).into()
}

/// `(Recommended)` marks a choice. The suffix is not part of the answer.
fn recommendation(label: &str) -> (&str, bool) {
    let trimmed = label.trim_end();
    for (open, close) in [('(', ')'), ('（', '）')] {
        if let Some(inner) = trimmed.strip_suffix(close)
            && let Some(at) = inner.rfind(open)
            && matches!(
                inner[at + open.len_utf8()..].to_lowercase().as_str(),
                "recommended" | "推荐"
            )
        {
            return (trimmed[..at].trim_end(), true);
        }
    }
    (label, false)
}

impl Question {
    fn read(v: &Value) -> Self {
        let labels: Vec<_> = v["options"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|option| s(&option["label"]))
            .collect();
        let choices = v["options"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|option| {
                let full = s(&option["label"]);
                let (short, recommended) = recommendation(full);
                // Keep the suffix when it tells two choices apart.
                let label = if labels.contains(&short) { full } else { short };
                Choice {
                    label: label.into(),
                    description: shown(&option["description"]),
                    recommended,
                }
            })
            .collect();
        Self {
            id: s(&v["id"]).into(),
            header: shown(&v["header"]),
            text: shown(&v["question"]),
            detail: shown(&v["detail"]),
            choices,
            multiple: v["multiSelect"] == true,
        }
    }
    /// A marked first choice, or every marked one when several are allowed.
    fn draft(&self) -> Draft {
        let selected = self
            .choices
            .iter()
            .enumerate()
            .filter(|(i, choice)| choice.recommended && (self.multiple || *i == 0))
            .map(|(i, _)| i)
            .collect();
        Draft {
            selected,
            ..Draft::default()
        }
    }
}

impl Ask {
    fn new(agent: &str, questions: &Value) -> Option<Self> {
        let raw = questions.as_array()?;
        let mut questions: Vec<_> = raw.iter().map(Question::read).collect();
        let first = raw.first()?;
        let intent = &first["intent"];
        let label = |key: &str| intent[key].as_str().map(str::to_owned);
        let known = |name: &str| {
            first["options"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|option| option["label"] == name)
        };
        let single = questions.len() == 1 && !questions[0].multiple;
        let form = match s(&intent["kind"]) {
            // The card offers one approval. Anything else is a plain question.
            "plan-review"
                if single
                    && !questions[0].detail.is_empty()
                    && questions[0].choices.len() <= 2
                    && label("approve").is_some_and(|name| known(&name)) =>
            {
                Form::Plan {
                    approve: label("approve")?,
                }
            }
            "approval" if single && label("approve").is_some() && label("reject").is_some() => {
                let display = &intent["display"];
                if let Some(text) = local(&display["question"]) {
                    questions[0].text = visible(text).into();
                }
                if let Some(text) = local(&display["detail"]) {
                    questions[0].detail = visible(text).into();
                }
                let remember = &intent["remember"];
                Form::Consent {
                    approve: label("approve")?,
                    reject: label("reject")?,
                    remember: remember["approve"]
                        .as_str()
                        .zip(remember["reject"].as_str())
                        .map(|(approve, reject)| (approve.into(), reject.into())),
                    subject: shown(&intent["subject"]["name"]),
                }
            }
            _ => Form::Questions,
        };
        let drafts = questions.iter().map(Question::draft).collect();
        Some(Self {
            event: None,
            agent: agent.into(),
            call: String::new(),
            since: None,
            number: 0,
            timeout: String::new(),
            timed: false,
            form,
            questions,
            drafts,
            index: 0,
            wait: Wait::None,
            engaged: false,
            holding: false,
            busy: false,
            over: false,
            folded: false,
            remember: false,
            error: String::new(),
            copy: None,
        })
    }
    /// A `user-questions/request` event.
    pub fn request(v: &Value) -> Option<Self> {
        let request = &v["request"];
        let mut ask = Self::new(s(&v["agentId"]), &request["questions"])?;
        ask.event = Some(v["eventId"].as_str()?.into());
        ask.call = s(&request["wait"]["callId"]).into();
        ask.since = v["position"].as_u64();
        ask.timed = request["wait"]["timed"] == true && !ask.call.is_empty();
        ask.timeout = s(&request["timeout"]["id"]).into();
        Some(ask)
    }
    /// A question that a session lists as open, without its event.
    pub fn listed(agent: &str, v: &Value) -> Option<Self> {
        let mut ask = Self::new(agent, &v["questions"])?;
        ask.call = v["callId"].as_str()?.into();
        Some(ask)
    }
    pub fn question(&self) -> &Question {
        &self.questions[self.index]
    }
    pub fn draft(&self) -> &Draft {
        &self.drafts[self.index]
    }
    pub fn is_last(&self) -> bool {
        self.index + 1 == self.questions.len()
    }
    /// Key of the subscription that keeps the deadline.
    pub fn watch(&self) -> Option<(String, &'static str, Value)> {
        let key = format!("ask:{}", self.event.as_ref()?);
        if self.timed {
            let args = json!({"agentId":self.agent,"callId":self.call});
            return Some((key, "userQuestions/attachWait", args));
        }
        if !self.timeout.is_empty() {
            let args = json!({"agentId":self.agent,"id":self.timeout});
            return Some((key, "userQuestions/watchTimeout", args));
        }
        None
    }
    pub fn frame(&mut self, v: &Value, now: Instant) {
        if v["held"] == true {
            self.wait = Wait::Held;
        } else if let Some(millis) = v["remainingMs"].as_u64()
            && self.wait == Wait::None
        {
            let end = now + Duration::from_millis(millis);
            self.wait = if self.timed {
                Wait::Continue(end)
            } else {
                Wait::Reject(end)
            };
        }
    }
    /// Seconds left, rounded up.
    pub fn seconds(&self, now: Instant) -> Option<u64> {
        match self.wait {
            Wait::Continue(end) | Wait::Reject(end) => Some(
                end.saturating_duration_since(now)
                    .as_millis()
                    .div_ceil(1000) as u64,
            ),
            _ => None,
        }
    }
    /// The user is working on the answer, so stop the clock. Returns whether
    /// the Harness has to be told.
    pub fn engage(&mut self) -> bool {
        self.engaged = true;
        match self.wait {
            Wait::Continue(_) => {
                self.wait = Wait::Held;
                false
            }
            // This clock runs until the Harness says that it stopped.
            Wait::Reject(_) => !std::mem::replace(&mut self.holding, true),
            Wait::None | Wait::Held => false,
        }
    }
    pub fn choose(&mut self, choice: usize) {
        self.error.clear();
        let multiple = self.question().multiple;
        let last = self.is_last();
        let draft = &mut self.drafts[self.index];
        draft.skipped = false;
        if multiple {
            match draft.selected.iter().position(|i| *i == choice) {
                Some(at) => {
                    draft.selected.remove(at);
                }
                None => draft.selected.push(choice),
            }
            return;
        }
        *draft = Draft {
            selected: vec![choice],
            ..Draft::default()
        };
        if !last {
            self.index += 1;
        }
    }
    pub fn write(&mut self, text: &str) {
        self.error.clear();
        let multiple = self.question().multiple;
        let draft = &mut self.drafts[self.index];
        draft.custom = text.into();
        draft.skipped = false;
        // One answer is allowed, so typing replaces the choice.
        if !multiple && !text.is_empty() {
            draft.selected.clear();
        }
    }
    pub fn go(&mut self, by: isize) {
        self.error.clear();
        let last = self.questions.len() - 1;
        self.index = self.index.saturating_add_signed(by).min(last);
    }
    /// Skip this question. Returns true when all of them are done.
    pub fn skip(&mut self) -> bool {
        self.error.clear();
        self.drafts[self.index] = Draft {
            skipped: true,
            ..Draft::default()
        };
        if self.is_last() {
            return true;
        }
        self.index += 1;
        false
    }
    /// Continue with the next question. Returns true when all are done.
    pub fn next(&mut self) -> bool {
        if !self.draft().answered() {
            self.error = "请选择一个选项或填写自定义答案。".into();
            return false;
        }
        if self.is_last() {
            return true;
        }
        self.go(1);
        false
    }
    /// The complete batch, or `None` after moving to an open question.
    pub fn answer(&mut self) -> Option<Value> {
        let open = self
            .drafts
            .iter()
            .position(|draft| !draft.answered() && !draft.skipped);
        if let Some(open) = open {
            self.index = open;
            self.error = "请先完成这道问题。".into();
            return None;
        }
        Some(self.batch())
    }
    /// What was chosen and typed, in the form that the history has as well.
    pub fn batch(&self) -> Value {
        let answers: Vec<_> = self
            .questions
            .iter()
            .zip(&self.drafts)
            .map(|(question, draft)| {
                let custom = draft.custom.trim();
                let mut selected = draft.selected.clone();
                selected.sort_unstable();
                let selected: Vec<_> = selected
                    .into_iter()
                    .filter(|_| question.multiple || custom.is_empty())
                    .map(|i| question.choices[i].label.as_str())
                    .collect();
                let mut answer = json!({"id":question.id,"selected":selected});
                if !custom.is_empty() {
                    answer["custom"] = json!(custom);
                }
                answer
            })
            .collect();
        json!({"answers":answers})
    }
    /// The reply to a plan or consent card.
    pub fn decide(&self, approved: bool) -> Option<Value> {
        let label = match &self.form {
            Form::Plan { approve } if approved => approve,
            Form::Consent {
                approve,
                reject,
                remember,
                ..
            } => match (remember.as_ref().filter(|_| self.remember), approved) {
                (Some((label, _)), true) | (Some((_, label)), false) => label,
                (None, true) => approve,
                (None, false) => reject,
            },
            _ => return None,
        };
        Some(json!({"answers":[{"id":self.questions[0].id,"selected":[label]}]}))
    }
    /// Text worth keeping when the Harness withdraws the request. It goes to
    /// the composer, where a slash at the start would make it a command.
    pub fn leftover(&self) -> String {
        let text = self
            .questions
            .iter()
            .zip(&self.drafts)
            .filter(|(_, draft)| !draft.custom.trim().is_empty())
            .map(|(question, draft)| format!("{}\n{}", question.text, draft.custom.trim()))
            .collect::<Vec<_>>()
            .join("\n\n");
        if text.trim_start().starts_with('/') {
            return format!("提问：{text}");
        }
        text
    }
}

/// How a client ends a request without an answer.
pub fn rejection(timed_out: bool) -> Value {
    let (code, message) = if timed_out {
        (
            "ASK_TIMED_OUT",
            "ask_user_question timed out before the user answered",
        )
    } else {
        ("ASK_CANCELLED", "the user cancelled ask_user_question")
    };
    json!({"kind":"rejected","error":{"name":"UserQuestionError","message":message,"code":code}})
}

#[cfg(test)]
mod tests {
    use super::*;
    fn request(questions: Value) -> Value {
        json!({"agentId":"s","eventId":"e","request":{"questions":questions}})
    }
    fn three() -> Ask {
        Ask::request(&request(json!([
            {"id":"a","question":"平台？","options":[{"label":"Linux (Recommended)"},{"label":"macOS"}]},
            {"id":"b","question":"范围？","multiSelect":true,"options":[{"label":"终端"},{"label":"图片（推荐）"}]},
            {"id":"c","question":"备注？"},
        ])))
        .unwrap()
    }
    #[test]
    fn a_batch_is_sent_once_every_question_is_answered_or_skipped() {
        let mut ask = three();
        assert_eq!(ask.form, Form::Questions);
        // Marked choices start selected, and lose their suffix.
        assert_eq!(ask.draft().selected, [0]);
        assert_eq!(ask.question().choices[0].label, "Linux");
        assert!(ask.answer().is_none());
        assert_eq!((ask.index, ask.error.is_empty()), (2, false));
        ask.go(-9);
        ask.choose(1);
        assert_eq!(ask.index, 1, "a single choice moves on");
        ask.choose(0);
        assert_eq!(ask.index, 1, "several choices stay");
        ask.write("另加时间线");
        assert!(!ask.next());
        assert!(!ask.next(), "an empty answer needs an explicit skip");
        assert!(ask.skip());
        assert_eq!(
            ask.answer().unwrap(),
            json!({"answers":[
                {"id":"a","selected":["macOS"]},
                {"id":"b","selected":["终端","图片"],"custom":"另加时间线"},
                {"id":"c","selected":[]},
            ]})
        );
    }
    #[test]
    fn typing_replaces_a_single_choice() {
        let mut ask = three();
        ask.write(" 自定义 ");
        assert!(ask.draft().selected.is_empty());
        ask.go(1);
        ask.go(1);
        ask.write("好");
        assert_eq!(
            ask.answer().unwrap()["answers"][0],
            json!({"id":"a","selected":[],"custom":"自定义"})
        );
        assert_eq!(ask.leftover(), "平台？\n自定义\n\n备注？\n好");
        ask.go(-2);
        ask.choose(0);
        assert_eq!(ask.drafts[0].custom, "", "a choice replaces the text");
    }
    #[test]
    fn what_is_left_of_a_question_is_not_a_command() {
        for (asked, typed, left) in [
            ("/goal a", "b", "提问：/goal a\nb"),
            (" /goal a", "b", "提问： /goal a\nb"),
            ("", "/goal a", "提问：\n/goal a"),
            ("a", "/goal b", "a\n/goal b"),
        ] {
            let mut ask = Ask::request(&request(json!([{"id":"q","question":asked}]))).unwrap();
            ask.write(typed);
            assert_eq!(ask.leftover(), left);
        }
    }
    #[test]
    fn a_suffix_that_tells_choices_apart_is_kept() {
        let ask = Ask::request(&request(json!([{"id":"a","question":"?","options":[{"label":"A"},{"label":"A (Recommended)"}]}]))).unwrap();
        assert_eq!(ask.question().choices[1].label, "A (Recommended)");
        assert!(
            ask.draft().selected.is_empty(),
            "only a marked first choice is preselected"
        );
        assert_eq!(
            recommendation("用法 (recommended by me)"),
            ("用法 (recommended by me)", false)
        );
    }
    #[test]
    fn plans_and_consent_have_fixed_answers() {
        let plan = json!({"id":"p","question":"执行？","detail":"# 计划","options":[{"label":"Approve"},{"label":"Reject"}],
            "intent":{"kind":"plan-review","approve":"Approve"}});
        let ask = Ask::request(&request(json!([plan]))).unwrap();
        assert_eq!(
            ask.form,
            Form::Plan {
                approve: "Approve".into()
            }
        );
        assert_eq!(
            ask.decide(true).unwrap()["answers"][0]["selected"],
            json!(["Approve"])
        );
        assert!(
            ask.decide(false).is_none(),
            "a change request cancels instead"
        );
        let mut unknown = plan.clone();
        unknown["intent"]["approve"] = json!("Missing");
        assert_eq!(
            Ask::request(&request(json!([unknown]))).unwrap().form,
            Form::Questions
        );

        let consent = json!({"id":"p","question":"Allow?","options":[{"label":"Y"},{"label":"N"}],"intent":{
            "kind":"approval","approve":"Y","reject":"N","remember":{"approve":"Y!","reject":"N!"},
            "subject":{"name":"备忘录"},"display":{"question":{"en":"Allow?","zh":"允许访问？"}}}});
        let mut ask = Ask::request(&request(json!([consent]))).unwrap();
        assert_eq!(ask.question().text, "允许访问？");
        let label = |ask: &Ask, yes| ask.decide(yes).unwrap()["answers"][0]["selected"][0].clone();
        assert_eq!(
            (label(&ask, true), label(&ask, false)),
            (json!("Y"), json!("N"))
        );
        ask.remember = true;
        assert_eq!(
            (label(&ask, true), label(&ask, false)),
            (json!("Y!"), json!("N!"))
        );
    }
    /// The user agrees to what these say. An answer names a choice as it is.
    #[test]
    fn a_question_shows_every_character() {
        let (odd, shown) = ("a\u{202e}b", r"a\u{202e}b");
        let question = json!({"id":"q","header":odd,"question":odd,"detail":odd,
            "options":[{"label":odd,"description":odd}]});
        let mut ask = Ask::request(&request(json!([question]))).unwrap();
        let read = ask.question();
        for text in [
            &read.header,
            &read.text,
            &read.detail,
            &read.choices[0].description,
        ] {
            assert_eq!(text, shown);
        }
        ask.choose(0);
        assert_eq!(
            ask.answer().unwrap()["answers"][0]["selected"],
            json!([odd])
        );
        let text = json!({"zh":odd});
        let consent = json!({"id":"q","question":"?","intent":{"kind":"approval","approve":"Y",
            "reject":"N","subject":{"name":odd},"display":{"question":text,"detail":text}}});
        let ask = Ask::request(&request(json!([consent]))).unwrap();
        let Form::Consent { subject, .. } = &ask.form else {
            panic!("{:?}", ask.form);
        };
        for text in [subject, &ask.question().text, &ask.question().detail] {
            assert_eq!(text, shown);
        }
    }
    #[test]
    fn working_on_an_answer_stops_the_clock() {
        let now = Instant::now();
        let mut v = request(json!([{"id":"a","question":"?"}]));
        v["request"]["wait"] = json!({"callId":"c","timed":true});
        let mut ask = Ask::request(&v).unwrap();
        assert_eq!(ask.watch().unwrap().1, "userQuestions/attachWait");
        assert!(!ask.engage());
        ask.frame(&json!({"remainingMs":1500}), now);
        assert_eq!(ask.seconds(now), Some(2));
        assert!(!ask.engage(), "this client holds the wait itself");
        assert_eq!((ask.seconds(now), &ask.wait), (None, &Wait::Held));
        ask.frame(&json!({"remainingMs":900}), now);
        assert_eq!(ask.wait, Wait::Held);

        v["request"] = json!({"questions":[{"id":"a","question":"?"}],"timeout":{"id":"t"}});
        let mut ask = Ask::request(&v).unwrap();
        assert_eq!(ask.watch().unwrap().1, "userQuestions/watchTimeout");
        ask.frame(&json!({"remainingMs":900}), now);
        assert!(ask.engage(), "the Harness owns this deadline");
        assert!(!ask.engage(), "it is asked once");
        assert_eq!(ask.seconds(now), Some(1), "and has not agreed yet");
        ask.frame(&json!({"held":true}), now);
        assert_eq!(ask.wait, Wait::Held);
    }
    #[test]
    fn a_listed_question_has_no_event() {
        let row = json!({"callId":"c","questions":[{"id":"a","question":"?"}]});
        let ask = Ask::listed("s", &row).unwrap();
        assert!(ask.event.is_none() && ask.watch().is_none());
        assert_eq!(ask.call, "c");
        for broken in [json!([]), json!(null), json!({})] {
            assert!(Ask::request(&request(broken)).is_none());
        }
        assert_eq!(rejection(false)["error"]["code"], "ASK_CANCELLED");
    }
}
