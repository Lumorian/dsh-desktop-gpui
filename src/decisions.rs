//! Cards for the decisions of ask.rs and for tool approvals. They take the
//! place of the composer until the session can go on.
use super::*;
use crate::{
    aim::Target,
    ask::{Ask, Form, Wait, rejection},
    calls::{Call, Status},
    markdown::{self, Block},
    sheet::visible,
    view::*,
};
use gpui_component::input::Textarea;
use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};
use uuid::Uuid;

/// Pause before a subscription that broke off is started again.
const AGAIN: Duration = Duration::from_millis(if cfg!(test) { 10 } else { 2000 });

/// How long an approval waits for its call before it says so. The call comes
/// from another stream, and can be on a page of the history that is not loaded.
const READING: Duration = Duration::from_secs(3);

/// How many answers are kept in case they were late. That news comes over
/// another connection than the reply, so no time is long enough to wait for it.
const KEPT: usize = 32;

/// What an approval shows of its call. A call can hold a whole file, so it is
/// only read once.
#[derive(Clone)]
pub struct Request {
    event: String,
    call: Arc<Call>,
    /// The tool and what it works on, never shortened.
    tool: String,
    lines: chat::Laid<sheet::Sheet>,
}

/// Which call a request is for.
enum Asking {
    Call(Arc<Call>),
    /// The history has not come that far.
    Unread,
    /// The request does not say it.
    Unnamed,
    /// The one with this id cannot be it.
    Other,
    /// It does not matter any more.
    Over,
}

#[derive(Default)]
pub struct Desk {
    pub asks: Vec<Ask>,
    /// Requests that were withdrawn, or cut off by a lost connection. Their
    /// drafts return when the Harness names the same questions again.
    pub lost: Vec<Ask>,
    /// Prepared text of the visible card, by request.
    detail: Option<(String, chat::Laid<Vec<Block>>)>,
    pub request: Option<Request>,
    /// The approval whose call is not known, and whether it took too long.
    unread: Option<(String, bool, Task<()>)>,
    /// Questions that this client answered, until the history has the answer.
    answered: Vec<Ask>,
    /// Calls of the open session that wait for an answer. It can still go on
    /// without one.
    listed: HashSet<String>,
    /// By session and call, how many questions with that id had an answer when
    /// one of them was last listed as open. The next answer is for that one.
    settled: HashMap<(String, String), usize>,
    /// Calls of the open session with an answer that came late, and the record
    /// that took it out of the inbox.
    replies: HashMap<String, Option<u64>>,
    /// The record that ended the last turn of the open session.
    turn: Option<u64>,
    /// The approval that the user selected. The focus alone stays where it
    /// is when the next request takes the place of an answered one.
    selected: Option<Value>,
    /// The question that `scroll` belongs to.
    shown: Option<(String, usize)>,
    scroll: ScrollHandle,
    /// The same for the approval on screen.
    read: (String, ScrollHandle),
}

impl Desk {
    /// The answers that may still turn out to be late.
    #[cfg(all(test, not(windows)))]
    pub fn waiting(&self) -> usize {
        self.answered.len()
    }
    /// The cards are covered, or not on screen at all.
    pub fn covered(&mut self) {
        self.selected = None;
    }
    /// Another session is opened. Its history has to be read first. When this
    /// one is opened again, its list tells what became of an answer.
    pub fn leave(&mut self) {
        self.unread = None;
        self.listed.clear();
        let asks = std::mem::take(&mut self.asks).into_iter();
        let (replied, asks): (Vec<_>, _) = asks.partition(|ask| self.replied(ask));
        self.asks = asks;
        self.lost.extend(replied);
        self.replies.clear();
        self.turn = None;
    }
    /// An answer that came late waits in the inbox of the session, and then for
    /// the step that took it to begin. Until then, the question is listed as
    /// open. It is open again when the turn ended without that step.
    fn replied(&self, ask: &Ask) -> bool {
        let reply = self.replies.get(&ask.call);
        let reply = reply.filter(|_| ask.event.is_none());
        reply.is_some_and(|taken| taken.is_none() || self.turn < *taken)
    }
}

/// Names a question among those of all sessions. The id of a call is only
/// unique within its session, and a later call can have it again.
fn key(ask: &Ask) -> String {
    match &ask.event {
        Some(event) => event.clone(),
        None => format!(
            "call:{}:{}:{}:{:?}",
            ask.agent, ask.call, ask.number, ask.questions
        ),
    }
}
/// The answers that are listed under the id of a call, the oldest first.
fn answers<'a>(settled: &'a [Value], call: &'a str) -> impl Iterator<Item = &'a Value> {
    settled.iter().filter(move |row| row["callId"] == *call)
}
/// A click on the card of one question. When it arrives, another question or
/// the next step may have taken the place of the card.
fn on_ask<F>(
    ask: &Ask,
    cx: &Context<Desktop>,
    act: F,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + use<F>
where
    F: Fn(&mut Desktop, usize, &mut Window, &mut Context<Desktop>) + 'static,
{
    let (shown, view) = ((key(ask), ask.index), cx.weak_entity());
    move |_, w, cx| {
        let _ = view.update(cx, |this, cx| {
            let mut asks = this.desk.asks.iter();
            let at = asks.position(|ask| (key(ask), ask.index) == shown);
            if let Some(at) = at {
                act(this, at, w, cx);
                this.sync_ask(w, cx);
            }
        });
    }
}
/// The same for a click that can end a question. Nobody has read that before
/// all of it is on screen.
fn on_read<F>(
    ask: &Ask,
    cx: &Context<Desktop>,
    act: F,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + use<F>
where
    F: Fn(&mut Desktop, usize, &mut Window, &mut Context<Desktop>) + 'static,
{
    on_ask(ask, cx, move |this, at, w, cx| {
        if this.readable(at) {
            act(this, at, w, cx);
        }
    })
}
/// Text that a test can look for.
fn text(text: String) -> Div {
    div().mark(format!("text {text}")).child(text)
}
fn card() -> Div {
    col()
        .w_full()
        .max_w(px(712.))
        .bg(white())
        .rounded(px(20.))
        .border_1()
        .border_color(rgb(0xe0e2e6))
        .overflow_hidden()
        .shadow(vec![BoxShadow {
            inset: false,
            color: rgba(0x00000012).into(),
            offset: point(px(0.), px(2.)),
            blur_radius: px(14.),
            spread_radius: px(0.),
        }])
}
fn dark(id: &'static str, label: &str, enabled: bool) -> Stateful<Div> {
    row()
        .id(id)
        .h(px(34.))
        .px_4()
        .rounded(px(10.))
        .justify_center()
        .bg(rgb(if enabled { INK } else { 0xa9adb4 }))
        .text_color(white())
        .when(enabled, |x| {
            x.cursor_pointer().hover(|x| x.bg(rgb(0x30343a)))
        })
        .child(text(label.to_owned()))
}
fn light(id: &'static str, label: &str) -> Stateful<Div> {
    row()
        .id(id)
        .h(px(34.))
        .px_4()
        .rounded(px(10.))
        .justify_center()
        .border_1()
        .border_color(rgb(LINE_COLOR))
        .cursor_pointer()
        .hover(|x| x.bg(rgb(PAPER)))
        .child(text(label.to_owned()))
}

impl Desktop {
    /// The question on screen. One that the user is answering stays, and one
    /// that the session waits for comes before those it went on without.
    pub fn ask_index(&self) -> Option<usize> {
        let asks = self.desk.asks.iter().enumerate();
        asks.filter(|(_, ask)| ask.agent == self.session && !self.desk.replied(ask))
            .max_by_key(|(i, ask)| (!ask.folded, ask.engaged, ask.event.is_some(), *i))
            .map(|(i, _)| i)
    }
    /// The decision that a session waits for, for its row in the sidebar.
    pub fn waiting_for(&self, session: &str) -> Option<&'static str> {
        if self
            .approvals
            .items
            .iter()
            .any(|item| item["agentId"] == session)
        {
            return Some("待审批");
        }
        self.desk
            .asks
            .iter()
            .any(|ask| ask.agent == session && ask.event.is_some())
            .then_some("待回答")
    }
    pub fn add_ask(&mut self, mut ask: Ask, w: &mut Window, cx: &mut Context<Self>) {
        let id = key(&ask);
        // One that is over just waits for the reply to its answer.
        let mut asks = self.desk.asks.iter();
        if asks.any(|other| key(other) == id && !other.over) {
            return;
        }
        // The text is no identity, because two can ask the same. An open
        // question has the same event in every connection. That of a call can
        // also go on without one.
        let call = |old: &Ask| (&old.agent, &old.call) == (&ask.agent, &ask.call);
        let same = |old: &Ask| match ask.event {
            Some(_) => old.event == ask.event,
            None => call(old) && old.questions == ask.questions,
        };
        if let Some(at) = self.desk.lost.iter().rposition(same) {
            let old = self.desk.lost.remove(at);
            (ask.drafts, ask.index, ask.engaged) = (old.drafts, old.index, old.engaged);
            if let Some(copy) = old.copy {
                self.drop_copy(&ask.agent, copy, w, cx);
            }
        }
        // A call has one question at a time, so any other one of it is over.
        if !ask.call.is_empty() {
            let over: Vec<_> = self.desk.lost.extract_if(.., |old| call(old)).collect();
            over.into_iter().for_each(|old| self.give_up(old, w, cx));
        }
        if let Some((key, method, args)) = ask.watch()
            && let Some(jobs) = &self.jobs
        {
            let _ = jobs.send(Job::Watch(key, method, args));
            self.count_down(id, cx);
        }
        self.desk.asks.push(ask);
        self.sync_ask(w, cx);
    }
    /// Redraw the remaining seconds, and end a wait this client owns.
    fn count_down(&self, id: String, cx: &mut Context<Self>) {
        cx.spawn(async move |view, cx| {
            loop {
                // A test moves this clock on. With a real one, and a slow frame
                // after each tick, it would never catch up.
                let timer = cx.background_executor().timer(Duration::from_millis(500));
                timer.await;
                let open = view.update(cx, |this, cx| {
                    let at = this.desk.asks.iter().position(|ask| key(ask) == id);
                    let Some(at) = at else { return false };
                    if let Wait::Continue(end) = this.desk.asks[at].wait
                        && Instant::now() >= end
                        && !this.desk.asks[at].busy
                    {
                        this.settle_ask(at, rejection(true), cx);
                    }
                    cx.notify();
                    true
                });
                if !open.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }
    /// Show the text of the current question in the input field.
    pub fn sync_ask(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let text = self
            .ask_index()
            .map(|at| self.desk.asks[at].draft().custom.clone())
            .unwrap_or_default();
        if self.ask_input.read(cx).value().as_ref() != text {
            self.ask_input
                .update(cx, |input, cx| input.set_value(text, w, cx));
        }
        let shown = self
            .ask_index()
            .map(|at| (key(&self.desk.asks[at]), self.desk.asks[at].index));
        // Choosing an answer must not move a long list back to its start.
        if shown != self.desk.shown {
            let id = |shown: &Option<(String, usize)>| shown.as_ref().map(|(id, _)| id.clone());
            // Keys that were meant for another question must not answer this
            // one, which may come with a choice that is already selected.
            if id(&shown) != id(&self.desk.shown) && self.ask_input.focus_handle(cx).is_focused(w) {
                w.blur(cx);
            }
            self.desk.scroll = ScrollHandle::new();
            self.desk.shown = shown;
        }
        cx.notify();
    }
    pub fn ask_typed(&mut self, cx: &mut Context<Self>) {
        let text = self.ask_input.read(cx).value().to_string();
        if let Some(at) = self.ask_index()
            && self.desk.asks[at].draft().custom != text
        {
            self.engage_ask(at);
            self.desk.asks[at].write(&text);
            cx.notify();
        }
    }
    fn engage_ask(&mut self, at: usize) {
        let ask = &mut self.desk.asks[at];
        if ask.engage()
            && let Some((watch, ..)) = ask.watch()
        {
            let args = json!({"agentId":ask.agent,"id":ask.timeout});
            let sent = self.start(watch, "userQuestions/holdTimeout", args, None);
            self.desk.asks[at].holding = sent;
        }
    }
    fn watched(&self, watch: &str) -> Option<usize> {
        let mut asks = self.desk.asks.iter();
        asks.position(|ask| ask.watch().is_some_and(|(key, ..)| key == watch))
    }
    /// If the Harness did not agree, its clock is still running, and the next
    /// thing that the user does asks again.
    pub fn hold_replied(&mut self, watch: &str, result: anyhow::Result<Value>) {
        if let Some(at) = self.watched(watch) {
            let ask = &mut self.desk.asks[at];
            ask.holding = false;
            if matches!(result, Ok(Value::Bool(true))) {
                ask.wait = Wait::Held;
            }
        }
    }
    /// News about the deadline of a question.
    pub fn ask_frame(&mut self, watch: &str, frame: &Value) {
        let Some(at) = self.watched(watch) else {
            return;
        };
        self.desk.asks[at].frame(frame, Instant::now());
        // The user was faster than the first news.
        if self.desk.asks[at].engaged {
            self.engage_ask(at);
        }
    }
    /// The news about a deadline ended. Unless it was lifted, the question is
    /// about to be withdrawn, or the connection broke. Then ask again.
    pub fn ask_unwatched(&mut self, watch: &str, cx: &mut Context<Self>) {
        let Some(at) = self.watched(watch) else {
            return;
        };
        let ask = &mut self.desk.asks[at];
        if ask.wait == Wait::Held && !ask.timed {
            return;
        }
        ask.wait = Wait::None;
        let watch = watch.to_owned();
        cx.spawn(async move |view, cx| {
            async_io::Timer::after(AGAIN).await;
            let _ = view.update(cx, |this, _| {
                if let Some(at) = this.watched(&watch)
                    && let Some((key, method, args)) = this.desk.asks[at].watch()
                    && let Some(jobs) = &this.jobs
                {
                    let _ = jobs.send(Job::Watch(key, method, args));
                }
            });
        })
        .detach();
    }
    fn settle_ask(&mut self, at: usize, outcome: Value, cx: &App) {
        let ask = &mut self.desk.asks[at];
        ask.busy = true;
        ask.error.clear();
        let ask = &self.desk.asks[at];
        let sent = match &ask.event {
            Some(event) => {
                let args = json!({"clientId":self.client,"eventId":event,"outcome":outcome});
                let job = Job::Call("$events/result", self.epoch, args);
                self.jobs
                    .as_ref()
                    .is_some_and(|jobs| jobs.send(job).is_ok())
            }
            None => {
                self.desk.replies.remove(&ask.call);
                let args = json!({"agentId":ask.agent,"callId":ask.call,"answer":outcome["value"]});
                self.start(key(ask), "userQuestions/answer", args, None)
            }
        };
        if !sent {
            self.offline("连接已断开，回答未发送".into(), cx);
        }
    }
    fn answer_ask(&mut self, at: usize, answer: Value, cx: &App) {
        self.settle_ask(at, json!({"kind":"result","value":answer}), cx);
    }
    fn submit_ask(&mut self, at: usize, cx: &App) {
        if self.desk.asks[at].busy || !self.readable(at) {
            return;
        }
        self.engage_ask(at);
        if self.desk.asks[at].next()
            && let Some(answer) = self.desk.asks[at].answer()
        {
            self.answer_ask(at, answer, cx);
        }
    }
    pub fn ask_enter(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(at) = self.ask_index().filter(|_| self.aim.meant()) {
            self.submit_ask(at, cx);
            self.sync_ask(w, cx);
        }
    }
    /// Take a question away, and stop its clock.
    fn take_ask(&mut self, at: usize) -> Ask {
        let ask = self.desk.asks.remove(at);
        if let (Some((key, ..)), Some(jobs)) = (ask.watch(), &self.jobs) {
            let _ = jobs.send(Job::Unwatch(key));
        }
        ask
    }
    /// Remove a request that is done. `answered` tells whether by this client.
    pub fn close_ask(
        &mut self,
        event: &str,
        answered: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let asks = &self.desk.asks;
        let at = asks
            .iter()
            .position(|ask| ask.event.as_deref() == Some(event));
        // The Harness withdraws a question from every client but the one whose
        // answer it took. An answer that came too late gets the same reply, in
        // front of this news or after it.
        if answered {
            let done = at.map(|at| self.take_ask(at));
            // One that ended by the clock holds nothing that the user did, and
            // must not take the place of one that does.
            let used = |ask: &Ask| ask.engaged || !ask.leftover().is_empty();
            self.desk.answered.extend(done.filter(used));
            let extra = self.desk.answered.len().saturating_sub(KEPT);
            self.desk.answered.drain(..extra);
        } else {
            let mut answered = self.desk.answered.iter();
            let late = answered.position(|ask| ask.event.as_deref() == Some(event));
            let late = late.map(|at| self.desk.answered.remove(at));
            if let Some(mut ask) = at.map(|at| self.take_ask(at)).or(late) {
                // The session may go on without an answer, and lists that in a
                // moment. Then the card returns with all that was chosen.
                let unread =
                    ask.agent != self.session || self.subscription != crate::Subscription::Ready;
                if (unread || self.desk.listed.contains(&ask.call)) && !ask.call.is_empty() {
                    ask.busy = false;
                    self.desk.lost.push(ask);
                } else {
                    self.keep_text(&ask, w, cx);
                }
            }
        }
        self.sync_ask(w, cx);
    }
    /// The end of the history is there. That has all that came before the
    /// session was opened.
    pub fn history_opened(&mut self) {
        self.approvals.opened(&self.session);
        let (asks, last) = (self.desk.asks.iter_mut(), self.timeline.last);
        for ask in asks.filter(|ask| ask.agent == self.session && !ask.busy) {
            ask.since = ask.since.or(last);
        }
    }
    /// Whether the history has exactly this answer. Then it was taken. Another
    /// call can have the same id, so only the first result since the question
    /// was asked counts.
    fn recorded(&self, ask: &Ask) -> bool {
        let Some(since) = ask.since else {
            return false;
        };
        // A record can have an empty id as well.
        if ask.agent != self.session || ask.call.is_empty() {
            return false;
        }
        // There can be one that is not loaded.
        let first = self.timeline.before.unwrap_or_default();
        if first > since.saturating_add(1) {
            return false;
        }
        let call = self.timeline.calls.get(&ask.call);
        let mut results = call.into_iter().flat_map(|call| &call.results);
        let result = results.find(|(seq, _)| *seq > since);
        let output = result.and_then(|(_, text)| serde_json::from_str::<Value>(text).ok());
        output == Some(ask.batch())
    }
    /// Drop the answers that count, with their cards. Nothing else tells that,
    /// and another part of the history, or another session, can be on screen
    /// later. So look whenever there is something new.
    fn confirm_answers(
        &mut self,
        counts: impl Fn(&Self, &Ask) -> bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let answered = std::mem::take(&mut self.desk.answered).into_iter();
        self.desk.answered = answered.filter(|ask| !counts(self, ask)).collect();
        let sent = |this: &Self| {
            let mut asks = this.desk.asks.iter();
            asks.position(|ask| ask.busy && counts(this, ask))
        };
        while let Some(at) = sent(self) {
            self.take_ask(at);
            self.sync_ask(w, cx);
        }
    }
    /// There is a result of this call, or a page of the history. A result can
    /// be long, so others are not read again.
    pub fn results_read(&mut self, call: Option<&str>, w: &mut Window, cx: &mut Context<Self>) {
        let new = |ask: &Ask| call.is_none_or(|call| ask.call == call);
        self.confirm_answers(|this, ask| new(ask) && this.recorded(ask), w, cx);
    }
    /// A question that was withdrawn, or cut off, does not come back.
    fn give_up(&mut self, mut ask: Ask, w: &mut Window, cx: &mut Context<Self>) {
        if self.recorded(&ask) {
            return;
        }
        if ask.busy {
            self.keep_copy(&mut ask, cx);
        } else {
            self.keep_text(&ask, w, cx);
        }
    }
    /// Move what was typed for a question that ended into the composer. What
    /// is already there stays as it is, and the text becomes another draft.
    fn keep_text(&mut self, ask: &Ask, w: &mut Window, cx: &mut Context<Self>) {
        let text = ask.leftover();
        if text.is_empty() {
            return;
        }
        let open = ask.agent == self.session;
        let editor = self.editor(&ask.agent, cx);
        let mut typed = Draft {
            text,
            ..Draft::default()
        };
        if !editor.empty() {
            typed.note = "提问已结束，填写的内容保留在这份草稿里".into();
        } else if open {
            self.show_draft(typed, w, cx);
            return;
        }
        self.drafts.save(&ask.agent, typed);
        if !open && !editor.empty() {
            self.drafts.save(&ask.agent, editor);
        }
    }
    pub fn ask_answered(
        &mut self,
        event: &str,
        error: Option<String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match error {
            None => self.close_ask(event, true, w, cx),
            Some(error) => {
                let ask = self
                    .desk
                    .asks
                    .iter_mut()
                    .find(|ask| ask.event.as_deref() == Some(event));
                if let Some(ask) = ask {
                    ask.busy = false;
                    ask.error = format!("回答未送达，请重试 · {error}");
                }
            }
        }
    }
    /// The reply to an answer that came after the session went on.
    pub fn late_answered(
        &mut self,
        id: &str,
        result: anyhow::Result<Value>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let at = self
            .desk
            .asks
            .iter()
            .position(|ask| ask.event.is_none() && key(ask) == id);
        let Some(at) = at else { return };
        match result {
            Ok(Value::Bool(true)) => {
                let mut ask = self.desk.asks.remove(at);
                ask.busy = false;
                if ask.agent == self.session && !ask.over {
                    self.desk.replies.entry(ask.call.clone()).or_default();
                    self.desk.asks.insert(at, ask);
                } else if !ask.over {
                    self.desk.lost.push(ask);
                }
                self.sync_ask(w, cx);
            }
            _ if self.desk.asks[at].over => {
                let ask = self.desk.asks.remove(at);
                self.keep_text(&ask, w, cx);
                self.sync_ask(w, cx);
            }
            other => {
                let ask = &mut self.desk.asks[at];
                ask.busy = false;
                ask.error = match other {
                    Err(e) => format!("回答未送达，请重试 · {e}"),
                    Ok(_) => "这道问题已无法回答。".into(),
                };
            }
        }
    }
    /// Follow the answers that wait in the inbox. `seq` is the record that they
    /// belong to.
    pub fn inbox_changed(
        &mut self,
        seq: u64,
        inbox: &Value,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let queues = ["next-step", "next-turn"].map(|queue| inbox[queue].as_array());
        let sources = queues.into_iter().flatten().flatten().map(|v| &v["source"]);
        let replies = sources.filter(|source| source["kind"] == "user-question-reply");
        let calls: HashSet<_> = replies.map(|source| s(&source["callId"])).collect();
        for (call, taken) in &mut self.desk.replies {
            if !calls.contains(&**call) {
                taken.get_or_insert(seq);
            }
        }
        let calls = calls.into_iter().map(|call| (call.to_owned(), None));
        self.desk.replies.extend(calls);
        self.sync_ask(w, cx);
    }
    pub fn turn_ended(&mut self, seq: u64, w: &mut Window, cx: &mut Context<Self>) {
        self.desk.turn = Some(seq);
        self.sync_ask(w, cx);
    }
    /// Follow the questions a session continued without. `seq` is the record
    /// that they belong to.
    pub fn continued_questions(
        &mut self,
        seq: u64,
        view: &Value,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = view["active"].as_array().map_or(&[][..], Vec::as_slice);
        let waiting = rows.iter().filter(|row| row["state"] == "open");
        let calls = waiting.map(|row| s(&row["callId"]).to_owned());
        self.desk.listed = calls.collect();
        // One that was read does not count for the next question with that id.
        let late = |call: &str| {
            let mut rows = rows.iter().filter(|row| row["state"] == "continued");
            rows.any(|row| row["callId"] == *call)
        };
        let replies = &mut self.desk.replies;
        replies.retain(|call, taken| taken.is_none() || late(call));
        let session = self.session.clone();
        // An answer that came after the session went on is only listed here.
        // So are those to earlier calls, and one of them can have the same id.
        let settled = view["settled"].as_array().map_or(&[][..], Vec::as_slice);
        let mut known = std::mem::take(&mut self.desk.settled);
        let of = |ask: &Ask| (ask.agent.clone(), ask.call.clone());
        let listed = |ask: &Ask| {
            // The list can be from before the question.
            let new = ask.event.is_none() || ask.since.is_some_and(|since| since < seq);
            let before = known.get(&of(ask)).filter(|_| new && ask.agent == session);
            let next = before.and_then(|before| answers(settled, &ask.call).nth(*before));
            next.is_some_and(|row| row["answers"] == ask.batch()["answers"])
        };
        self.confirm_answers(|_, ask| listed(ask), w, cx);
        // A later call can have the same id. It asks something else, or there
        // are more answers by then.
        let open = rows.iter().filter_map(|row| {
            let mut ask = Ask::listed(&session, row)?;
            ask.number = answers(settled, &ask.call).count();
            Some((ask, row["state"] == "continued"))
        });
        let open: Vec<_> = open.collect();
        let same = |ask: &Ask, listed: &Ask| {
            let number = match ask.event {
                None => Some(ask.number),
                Some(_) => known.get(&of(ask)).copied(),
            };
            (&ask.agent, &ask.call) == (&session, &listed.call)
                && ask.questions == listed.questions
                && number.is_none_or(|number| number == listed.number)
        };
        // What is not listed any more was answered elsewhere, or its plugin
        // is gone. An answer on its way may still count.
        let asks = std::mem::take(&mut self.desk.asks).into_iter();
        let (ended, asks): (Vec<_>, _) = asks.partition(|ask| {
            let mut late = open.iter().filter(|(_, late)| *late);
            ask.event.is_none() && ask.agent == session && !late.any(|(other, _)| same(ask, other))
        });
        self.desk.asks = asks;
        // The same for those that were withdrawn, or open when the connection
        // was lost.
        let lost = std::mem::take(&mut self.desk.lost).into_iter();
        let (missed, lost): (Vec<_>, _) = lost.partition(|ask| {
            let ours = ask.agent == session && !ask.call.is_empty();
            ours && !open.iter().any(|(other, _)| same(ask, other))
        });
        self.desk.lost = lost;
        for mut ask in ended {
            if listed(&ask) {
                continue;
            }
            if ask.busy {
                ask.over = true;
                self.desk.asks.push(ask);
            } else {
                self.keep_text(&ask, w, cx);
            }
        }
        for ask in missed {
            if !listed(&ask) {
                self.give_up(ask, w, cx);
            }
        }
        let late: Vec<_> = open.iter().filter(|(_, late)| *late).collect();
        for mut ask in late.into_iter().map(|(ask, _)| ask.clone()) {
            // Move the draft over when the foreground wait just ended. An answer
            // is too late then, and the news of that can still be on its way.
            // An older list is about an earlier question.
            let waited = |other: &Ask| {
                let listed = other.since.is_none_or(|since| since <= seq);
                other.event.is_some() && listed && same(other, &ask)
            };
            let open = self.desk.asks.iter().position(waited);
            let late = self.desk.answered.iter().position(waited);
            let old = open.map(|at| self.take_ask(at));
            let old = old.or_else(|| Some(self.desk.answered.remove(late?)));
            if let Some(old) = old {
                (ask.drafts, ask.index, ask.engaged) = (old.drafts, old.index, old.engaged);
            }
            self.add_ask(ask, w, cx);
        }
        for (ask, _) in &open {
            known.insert(of(ask), ask.number);
        }
        self.desk.settled = known;
        self.sync_ask(w, cx);
    }
    /// What is still open will be named again. Only for a question of a tool
    /// call, it is also told when it ended. The text for any other one stays
    /// within reach as a draft. That an answer was late is not told any more.
    pub fn asks_disconnected(&mut self, cx: &App) {
        for mut ask in std::mem::take(&mut self.desk.answered) {
            if ask.call.is_empty() {
                self.keep_copy(&mut ask, cx);
            } else {
                self.desk.lost.push(ask);
            }
        }
        for mut ask in std::mem::take(&mut self.desk.asks) {
            if ask.call.is_empty() {
                self.keep_copy(&mut ask, cx);
            }
            self.desk.lost.push(ask);
        }
    }
    /// Keep what was typed as a draft, and say that the connection was lost.
    fn keep_copy(&mut self, ask: &mut Ask, cx: &App) {
        let text = ask.leftover();
        if text.is_empty() {
            return;
        }
        let note = if ask.busy {
            "连接中断，回答的提交结果未知，填写的内容保留在这份草稿里"
        } else {
            "连接中断，为提问填写的内容保留在这份草稿里"
        };
        ask.copy = Some(Uuid::new_v4());
        let copy = Draft {
            text,
            note: note.into(),
            copy: ask.copy,
            ..Draft::default()
        };
        self.keep(&ask.agent, copy, cx);
    }
    /// A question is back with its text. The copy goes, unless the user has
    /// changed it.
    fn drop_copy(&mut self, session: &str, copy: Uuid, w: &mut Window, cx: &mut Context<Self>) {
        let editor = self.editor(session, cx);
        let unchanged = editor.copy == Some(copy);
        self.drafts.returned(session, copy);
        if session != self.session {
            let editor = if unchanged { Draft::default() } else { editor };
            self.drafts.save(session, editor);
        } else if unchanged {
            if self.error == editor.note {
                self.error.clear();
            }
            self.show_draft(Draft::default(), w, cx);
        }
    }
    fn dismiss_ask(&mut self, at: usize, cx: &App) {
        let ask = &mut self.desk.asks[at];
        // A question of a tool call stays open, the session can come back to
        // it. Without a call nothing could, so closing ends the request.
        if ask.call.is_empty() {
            self.settle_ask(at, rejection(false), cx);
        } else {
            ask.folded = true;
        }
    }
    /// Whether all of a question is on screen. Before that, nobody can answer.
    fn readable(&self, at: usize) -> bool {
        let ask = &self.desk.asks[at];
        let id = format!("{}#{}", key(ask), ask.index);
        let detail = self.desk.detail.as_ref().filter(|(shown, _)| *shown == id);
        let plain = matches!(ask.form, Form::Consent { .. });
        plain
            || ask.question().detail.is_empty()
            || detail.is_some_and(|(_, blocks)| blocks.is_ready())
    }
    fn detail_blocks(&mut self, at: usize, cx: &mut Context<Self>) -> chat::Laid<Vec<Block>> {
        let ask = &self.desk.asks[at];
        let id = format!("{}#{}", key(ask), ask.index);
        if let Some((ready, blocks)) = &self.desk.detail
            && *ready == id
        {
            return blocks.clone();
        }
        let text = ask.question().detail.clone();
        let read = move || markdown::agreed(&text);
        let blocks = Self::lay_out(None, read, |_| (), cx);
        self.desk.detail = Some((id, blocks.clone()));
        blocks
    }
    /// The card for the visible session, if it waits for a decision, and what
    /// Enter decides there.
    pub fn decision(&mut self, cx: &mut Context<Self>) -> Option<(Target, Stateful<Div>)> {
        // A press on the button of one card is no click on that of the next.
        let seat = |id: String, body: Div| {
            div()
                .id(SharedString::from(id))
                .w_full()
                .min_h_0()
                .px_4()
                .pt_3()
                .pb_4()
                .flex()
                .justify_center()
                .child(body)
        };
        let approval = self
            .approvals
            .items
            .iter()
            .find(|item| item["agentId"] == self.session)
            .cloned();
        // Only as long as it stays on screen.
        let shown = approval.as_ref().map(|item| &item["eventId"]);
        if self.desk.selected.as_ref() != shown {
            self.desk.selected = None;
        }
        if let Some(approval) = approval {
            let id = s(&approval["eventId"]).to_owned();
            let card = self.approval_card(&approval, cx);
            let content = self.desk.request.as_ref().map(|shown| &shown.lines);
            let readable = content.is_some_and(chat::Laid::is_ready);
            return Some((Target::Approval(id.clone(), readable), seat(id, card)));
        }
        let at = self.ask_index()?;
        let ask = &self.desk.asks[at];
        if ask.folded {
            return None;
        }
        let (id, step) = (key(ask), ask.index);
        let body = match &ask.form {
            Form::Questions => self.question_card(at, cx),
            Form::Plan { .. } => self.plan_card(at, cx),
            Form::Consent { .. } => self.consent_card(at, cx),
        };
        let target = Target::Question(id.clone(), step, self.readable(at));
        Some((target, seat(id, body)))
    }
    /// Each folded question leaves one line above the composer.
    pub fn folded_asks(&self, cx: &mut Context<Self>) -> Vec<Stateful<Div>> {
        let mine = |ask: &&Ask| ask.folded && ask.agent == self.session && !self.desk.replied(ask);
        let folded = self.desk.asks.iter().filter(mine).enumerate();
        let line = |(i, ask): (usize, &Ask)| {
            row()
                .id(("unfold-ask", i))
                .mark(format!("unfold-{}", ask.call))
                .mx_auto()
                .mb_1()
                .w_full()
                .max_w(px(680.))
                .h(px(36.))
                .px_4()
                .rounded(px(12.))
                .bg(rgb(0xfff8eb))
                .cursor_pointer()
                .child(icon("circle-question-mark").text_color(rgb(ORANGE)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(ask.question().text.clone()),
                )
                .child(icon("chevron-up").size(px(14.)))
                .on_click(on_ask(ask, cx, |this, at, _, _| {
                    // One card is open at a time.
                    let session = this.session.clone();
                    for (i, ask) in this.desk.asks.iter_mut().enumerate() {
                        ask.folded = if ask.agent == session {
                            i != at
                        } else {
                            ask.folded
                        };
                    }
                }))
        };
        folded.map(line).collect()
    }
    fn wait_label(ask: &Ask) -> Option<String> {
        let seconds = ask.seconds(Instant::now());
        match ask.wait {
            Wait::Continue(_) => Some(format!("{} 秒后继续工作", seconds?)),
            Wait::Reject(_) => Some(format!("{} 秒后超时拒绝", seconds?)),
            Wait::Held => Some("会一直等你回答".into()),
            Wait::None if ask.event.is_none() => Some("已继续工作，仍可回答".into()),
            Wait::None => None,
        }
    }
    fn question_card(&mut self, at: usize, cx: &mut Context<Self>) -> Div {
        let detail = (!self.desk.asks[at].question().detail.is_empty()).then(|| {
            self.detail_blocks(at, cx)
                .get()
                .cloned()
                .unwrap_or_default()
        });
        let waiting = !self.readable(at);
        let ask = &self.desk.asks[at];
        let (question, draft) = (ask.question(), ask.draft());
        let busy = ask.busy;
        let (index, count) = (ask.index, ask.questions.len());
        let ticking = matches!(ask.wait, Wait::Continue(_) | Wait::Reject(_));
        let choices: Vec<_> = question
            .choices
            .iter()
            .enumerate()
            .map(|(i, choice)| {
                let selected = draft.selected.contains(&i);
                let mark = if question.multiple {
                    div()
                        .size(px(18.))
                        .rounded_sm()
                        .border_1()
                        .border_color(rgb(if selected { INK } else { 0xb8bdc5 }))
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(selected, |x| {
                            x.bg(rgb(INK))
                                .child(icon("check").size(px(12.)).text_color(white()))
                        })
                } else {
                    div()
                        .size(px(20.))
                        .rounded_md()
                        .bg(rgb(0xf0f1f3))
                        .text_xs()
                        .text_color(rgb(0x5a616b))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child((i + 1).to_string())
                };
                div()
                    .id(("choice", i))
                    .mark(format!("choice-{i}"))
                    .flex()
                    .gap_3()
                    .px_3()
                    .py(px(10.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(rgb(if selected && !question.multiple {
                        0xc8cdd5
                    } else {
                        0xffffff
                    }))
                    .when(selected && !question.multiple, |x| x.bg(rgb(0xf3f4f6)))
                    .child(div().pt(px(1.)).child(mark))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                row()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .font_weight(FontWeight::MEDIUM)
                                            .child(text(visible(&choice.label).into())),
                                    )
                                    .when(choice.recommended, |x| {
                                        x.child(
                                            div()
                                                .flex_shrink_0()
                                                .px(px(6.))
                                                .rounded_sm()
                                                .bg(rgb(0xe6eeff))
                                                .text_xs()
                                                .text_color(rgb(BLUE))
                                                .child("推荐"),
                                        )
                                    }),
                            )
                            .when(!choice.description.is_empty(), |x| {
                                x.child(
                                    div()
                                        .text_size(px(13.))
                                        .text_color(rgb(MUTED))
                                        .child(choice.description.clone()),
                                )
                            }),
                    )
                    .when(!busy && !waiting, |x| {
                        x.cursor_pointer()
                            .hover(|x| x.bg(rgb(PAPER)))
                            .on_click(once(on_read(ask, cx, move |this, at, _, _| {
                                this.engage_ask(at);
                                this.desk.asks[at].choose(i);
                            })))
                    })
            })
            .collect();
        let answered = !draft.selected.is_empty() || !draft.custom.trim().is_empty();
        let ready = !busy && !waiting && answered;
        let status = Self::wait_label(ask);
        let back = on_ask(ask, cx, |this, at, _, _| this.desk.asks[at].go(-1));
        let forward = on_read(ask, cx, |this, at, _, _| this.desk.asks[at].go(1));
        let last = ask.is_last();
        card()
            .child(
                row()
                    .pt_3()
                    .pl_5()
                    .pr_3()
                    .child(small(question.header.clone()).flex_1())
                    .children(status.map(small))
                    .when(ticking, |x| {
                        x.child(
                            light("take-time", "慢慢回答")
                                .h(px(26.))
                                .text_xs()
                                .on_click(on_ask(ask, cx, |this, at, _, _| this.engage_ask(at))),
                        )
                    })
                    .child(
                        button("fold-ask", "chevron-down", "")
                            .mark("fold-ask")
                            .on_click(on_ask(ask, cx, |this, at, _, _| {
                                this.desk.asks[at].folded = true;
                            })),
                    )
                    .when(!busy, |x| {
                        x.child(
                            button("dismiss-ask", "close", "")
                                .mark("dismiss-ask")
                                .on_click(once(on_ask(ask, cx, |this, at, _, cx| {
                                    this.dismiss_ask(at, cx)
                                }))),
                        )
                    }),
            )
            .child(
                col()
                    .id("ask-body")
                    .max_h(px(380.))
                    .px_3()
                    .pb_1()
                    .child(
                        div()
                            .px_2()
                            .pb_2()
                            .text_size(px(16.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(question.text.clone()),
                    )
                    .when(waiting, |x| {
                        x.child(small("正在整理内容…").mark("laying-out").px_2().pb_2())
                    })
                    .children(detail.map(|blocks| {
                        div().px_2().pb_2().children(
                            blocks
                                .iter()
                                .enumerate()
                                .map(|(i, block)| chat::block(1_000_000 + i, block, cx)),
                        )
                    }))
                    .children(choices)
                    .child(
                        div()
                            .flex()
                            .gap_3()
                            .px_3()
                            .py_1()
                            .child(
                                div()
                                    .pt(px(6.))
                                    .child(icon("pencil").size(px(16.)).text_color(rgb(MUTED))),
                            )
                            .child(
                                div().flex_1().min_w_0().mark("answer-text").child(
                                    Textarea::new(&self.ask_input)
                                        .appearance(false)
                                        .bordered(false)
                                        .disabled(busy),
                                ),
                            ),
                    )
                    .map(|body| scrolls(body, &self.desk.scroll))
                    .mark("ask-body"),
            )
            .child(
                row()
                    .px_4()
                    .py_3()
                    .when(count > 1, |x| {
                        x.child(
                            button("previous-question", "chevron-left", "")
                                .mark("previous-question")
                                .opacity(if index == 0 { 0.3 } else { 1. })
                                .on_click(back),
                        )
                        .child(div().text_sm().child(format!("{} / {count}", index + 1)))
                        .child(
                            button("next-question", "chevron-right", "")
                                .mark("next-question")
                                .opacity(if last || waiting { 0.3 } else { 1. })
                                .when(!waiting, |x| x.on_click(forward)),
                        )
                    })
                    .child(small(ask.error.clone()).flex_1().text_color(rgb(RED)))
                    .child(
                        light("skip-question", "跳过")
                            .mark("skip-question")
                            .opacity(if waiting { 0.3 } else { 1. })
                            .when(!busy && !waiting, |x| {
                                x.on_click(once(on_read(ask, cx, |this, at, _, cx| {
                                    this.engage_ask(at);
                                    if this.desk.asks[at].skip()
                                        && let Some(answer) = this.desk.asks[at].answer()
                                    {
                                        this.answer_ask(at, answer, cx);
                                    }
                                })))
                            }),
                    )
                    .child(
                        dark(
                            "submit-answer",
                            if busy {
                                "提交中…"
                            } else if last {
                                "提交"
                            } else {
                                "下一题"
                            },
                            ready,
                        )
                        .mark("submit-answer")
                        .when(ready, |x| {
                            x.on_click(once(on_ask(ask, cx, |this, at, _, cx| {
                                this.submit_ask(at, cx)
                            })))
                        }),
                    ),
            )
    }
    fn plan_card(&mut self, at: usize, cx: &mut Context<Self>) -> Div {
        let blocks = self.detail_blocks(at, cx);
        // Nobody can agree to what is not on screen yet.
        let waiting = !blocks.is_ready();
        let blocks = blocks.get().cloned().unwrap_or_default();
        let ask = &self.desk.asks[at];
        let busy = ask.busy;
        card()
            .border_color(rgb(0xf0c78a))
            .child(strip("计划待审", busy))
            .child(
                div()
                    .id("plan-body")
                    .max_h(px(420.))
                    .px_5()
                    .py_3()
                    .when(waiting, |x| {
                        x.child(small("正在整理内容…").mark("laying-out"))
                    })
                    .children(
                        blocks
                            .iter()
                            .enumerate()
                            .map(|(i, block)| chat::block(1_000_000 + i, block, cx)),
                    )
                    .map(|body| scrolls(body, &self.desk.scroll))
                    .mark("plan-body"),
            )
            .child(
                row()
                    .px_4()
                    .py_3()
                    .child(small(ask.error.clone()).flex_1().text_color(rgb(RED)))
                    .child(
                        light("change-plan", "要求修改")
                            .mark("change-plan")
                            .when(!busy, |x| {
                                x.on_click(once(on_ask(ask, cx, |this, at, w, cx| {
                                    this.settle_ask(at, rejection(false), cx);
                                    this.composer.update(cx, |input, cx| input.focus(w, cx));
                                })))
                            }),
                    )
                    .child(
                        dark("approve-plan", "同意执行", !busy && !waiting)
                            .mark("approve-plan")
                            .when(!busy && !waiting, |x| {
                                x.on_click(once(on_read(ask, cx, |this, at, _, cx| {
                                    if let Some(answer) = this.desk.asks[at].decide(true) {
                                        this.answer_ask(at, answer, cx);
                                    }
                                })))
                            }),
                    ),
            )
    }
    fn consent_card(&mut self, at: usize, cx: &mut Context<Self>) -> Div {
        let ask = &self.desk.asks[at];
        let busy = ask.busy;
        let Form::Consent {
            remember, subject, ..
        } = &ask.form
        else {
            return div();
        };
        let checked = ask.remember;
        let decide = |approved: bool| {
            once(on_ask(ask, cx, move |this, at, _, cx| {
                if let Some(answer) = this.desk.asks[at].decide(approved) {
                    this.engage_ask(at);
                    this.answer_ask(at, answer, cx);
                }
            }))
        };
        let (reject, allow) = (decide(false), decide(true));
        card()
            .border_color(rgb(0xf0c78a))
            .child(strip("等待审批", busy))
            .child(
                col()
                    .id("consent-body")
                    .max_h(px(336.))
                    .px_5()
                    .py_3()
                    .gap_1()
                    .when(!subject.is_empty(), |x| {
                        x.child(div().font_weight(FontWeight::MEDIUM).child(subject.clone()))
                    })
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(ask.question().text.clone()),
                    )
                    .when(!ask.question().detail.is_empty(), |x| {
                        x.child(
                            div()
                                .text_size(px(13.))
                                .text_color(rgb(MUTED))
                                .child(ask.question().detail.clone()),
                        )
                    })
                    .map(|body| scrolls(body, &self.desk.scroll))
                    .mark("consent-body"),
            )
            .child(
                row()
                    .px_4()
                    .py_3()
                    .when(remember.is_some(), |x| {
                        x.child(
                            row()
                                .id("remember")
                                .cursor_pointer()
                                .child(icon(if checked { "square-check" } else { "square" }))
                                .child(text(if subject.is_empty() {
                                    "记住我的选择".into()
                                } else {
                                    "记住对此应用的选择".into()
                                }))
                                .on_click(on_ask(ask, cx, |this, at, _, _| {
                                    this.engage_ask(at);
                                    let ask = &mut this.desk.asks[at];
                                    ask.remember = !ask.remember;
                                })),
                        )
                    })
                    .child(small(ask.error.clone()).flex_1().text_color(rgb(RED)))
                    .children(Self::wait_label(ask).map(small))
                    .child(light("reject-consent", "拒绝").when(!busy, |x| x.on_click(reject)))
                    .child(dark("allow-consent", "允许", !busy).when(!busy, |x| x.on_click(allow))),
            )
    }
    /// Requests and the history come over two connections, and the id of a call
    /// can come again. Once the history is read up to where the request was
    /// made, it has all earlier decisions. Then the one question about this
    /// call that is still open is that of the request.
    fn asking(&self, pending: &Value) -> Asking {
        let request = &pending["request"];
        let id = s(&request["callId"]);
        // A record can have an empty id as well.
        if id.is_empty() {
            return Asking::Unnamed;
        }
        let position = pending["position"].as_u64();
        if position.is_none() || self.timeline.last < position {
            return Asking::Unread;
        }
        let call = self.timeline.calls.get(id);
        let decided = |call: &Arc<Call>| !matches!(call.decision.as_str(), "" | "asked");
        match self.timeline.calls.open_questions(id) {
            0 if call.is_some_and(decided) => return Asking::Over,
            // It can be on an older page.
            0 => return Asking::Unread,
            1 => (),
            _ => return Asking::Other,
        }
        match call {
            // An earlier call with this id has ended, is one of another tool, or
            // still runs next to the one that asks.
            Some(call) if call.known => {
                let runs = call.status == Status::Running && !call.shared;
                if runs && call.name == s(&request["toolName"]) {
                    Asking::Call(call.clone())
                } else {
                    Asking::Other
                }
            }
            // The question alone does not tell what is called.
            _ => Asking::Unread,
        }
    }
    fn decide_approval(&mut self, event: &Value, allow: bool, cx: &mut Context<Self>) {
        let pending = self
            .approvals
            .items
            .iter()
            .find(|item| item["eventId"] == *event && item["agentId"] == self.session)
            .cloned();
        // The history can have gone on since the card was drawn.
        let fits = |pending: &Value| matches!(self.asking(pending), Asking::Call(_));
        if let Some(pending) = pending.filter(|pending| !allow || fits(pending)) {
            let decision = if allow { "allowed-once" } else { "rejected" };
            self.answer(&pending, Some(decision), cx);
            cx.notify();
        }
    }
    fn approval_card(&mut self, pending: &Value, cx: &mut Context<Self>) -> Div {
        let id = s(&pending["eventId"]).to_owned();
        let request = &pending["request"];
        let busy = self.approvals.sending(&id);
        let title = localized(&request["displayReason"])
            .or(request["reason"].as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("工具 {} 请求越权执行", s(&request["toolName"])));
        let title = visible(&title).into_owned();
        let shown = self.desk.request.take();
        let shown = shown.filter(|shown| shown.event == id);
        let asking = self.asking(pending);
        let ready = match &asking {
            Asking::Call(call) => Some(shown.unwrap_or_else(|| {
                let call = call.clone();
                let subject = match call.raw.trim() {
                    "" | "{}" | "null" => "没有参数".into(),
                    _ => call.subject(),
                };
                Request {
                    event: id.clone(),
                    call: call.clone(),
                    tool: visible(&format!("{} · {subject}", call.verb().1)).into(),
                    lines: Self::lay_out(None, move || sheet::asked(&call), |_| (), cx),
                }
            })),
            // The call can end before the answer is confirmed.
            _ => shown.filter(|_| busy),
        };
        self.desk.request.clone_from(&ready);
        if !matches!(asking, Asking::Unread) {
            self.desk.unread = None;
        } else if !matches!(&self.desk.unread, Some((event, ..)) if *event == id) {
            let timer = cx.background_executor().timer(READING);
            let timer = cx.spawn(async move |view, cx| {
                timer.await;
                let _ = view.update(cx, |this, cx| {
                    if let Some((_, late, _)) = &mut this.desk.unread {
                        *late = true;
                        cx.notify();
                    }
                });
            });
            self.desk.unread = Some((id.clone(), false, timer));
        }
        let missing = match asking {
            _ if ready.is_some() => None,
            Asking::Unnamed => Some("请求没有指明是哪次调用，无法核对内容，不能在这里允许。"),
            Asking::Other => Some("找到的调用与这次请求对不上，无法核对内容，不能在这里允许。"),
            Asking::Over => Some("这次请求已经有结果，不能再允许。"),
            _ => {
                let late = matches!(self.desk.unread, Some((_, true, _)));
                late.then_some("没有读到这次调用的内容，暂时不能允许。")
            }
        };
        // Nobody can agree to what is not on screen, however long it takes.
        let waiting = ready.as_ref().is_none_or(|ready| !ready.lines.is_ready());
        let keys = if waiting {
            "选中卡片后可按 Esc 拒绝"
        } else {
            "选中卡片后可按 Enter 允许、Esc 拒绝"
        };
        let full = ready
            .as_ref()
            .map(|ready| (title.clone(), ready.call.clone()));
        let (tool, sheet) = ready
            .map(|ready| (ready.tool, ready.lines.get().cloned()))
            .unzip();
        let sheet = sheet.flatten();
        const SHOWN: usize = 200;
        let cut = sheet
            .as_ref()
            .is_some_and(|sheet| sheet.lines.len() > SHOWN || sheet.is_cut());
        if self.desk.read.0 != id {
            self.desk.read = (id, ScrollHandle::new());
        }
        let event = &pending["eventId"];
        let (allow, reject, keyed) = (event.clone(), event.clone(), event.clone());
        let picked = event.clone();
        card()
            .border_color(rgb(0xf0c78a))
            .child(strip("等待审批", busy))
            .child(
                col()
                    .id("approval-body")
                    .track_focus(&self.decision_focus)
                    .on_click(cx.listener(move |this, event: &ClickEvent, w, cx| {
                        // Releasing Enter is a click on what has the focus. That
                        // can be the next card by now.
                        if !event.is_keyboard() {
                            this.desk.selected = Some(picked.clone());
                            w.focus(&this.decision_focus, cx);
                        }
                    }))
                    // Enter only counts after the card was selected, never
                    // while the user is still typing a message.
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                        if busy || event.is_held || event.keystroke.modifiers.modified() {
                            return;
                        }
                        if this.desk.selected.as_ref() != Some(&keyed) {
                            return;
                        }
                        match event.keystroke.key.as_str() {
                            "enter" if waiting || !this.aim.meant() => (),
                            "enter" => this.decide_approval(&keyed, true, cx),
                            "escape" => this.decide_approval(&keyed, false, cx),
                            _ => return,
                        }
                        cx.stop_propagation();
                    }))
                    .max_h(px(336.))
                    .px_5()
                    .py_3()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(text(title)),
                    )
                    .children(tool.map(|tool| text(tool).text_xs().text_color(rgb(MUTED))))
                    .when(waiting && missing.is_none(), |x| {
                        x.child(small("正在整理内容…").mark("laying-out"))
                    })
                    .when_some(missing, |x, text| {
                        x.child(small(text).text_color(rgb(ORANGE)).mark("unread-call"))
                    })
                    .children(sheet.filter(|sheet| !sheet.lines.is_empty()).map(|sheet| {
                        let width = chat::digits(&sheet);
                        div()
                            .mark("approval-lines")
                            .rounded(px(8.))
                            .bg(rgb(PAPER))
                            .p_2()
                            .children(
                                sheet
                                    .lines
                                    .iter()
                                    .take(SHOWN)
                                    .map(|line| chat::whole_line(line, width, cx)),
                            )
                    }))
                    .map(|body| scrolls(body, &self.desk.read.1))
                    .mark("approval"),
            )
            .children(full.map(|(title, call)| {
                row()
                    .px_5()
                    .when(cut, |x| {
                        x.child(
                            small("内容较长，这里没有显示完整。")
                                .mark("request-cut")
                                .text_color(rgb(ORANGE)),
                        )
                    })
                    .child(
                        button("full-request", "maximize-2", "查看完整请求")
                            .mark("full-request")
                            .text_xs()
                            .h(px(24.))
                            // A request can be a whole file, so it is only
                            // laid out when somebody wants to read it.
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let text = sheet::arguments(&call.raw);
                                this.open_detail(title.clone(), text.into(), cx);
                            })),
                    )
            }))
            .when(missing.is_some(), |x| {
                x.child(
                    row().px_5().child(
                        button("request-web", "external-link", "打开网页")
                            .mark("request-web")
                            .text_xs()
                            .h(px(24.))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if !this.url.is_empty() {
                                    cx.open_url(&this.url);
                                }
                            })),
                    ),
                )
            })
            .child(
                row()
                    .px_4()
                    .py_3()
                    .child(small(keys).flex_1().mark(keys))
                    .child(light("deny", "拒绝").mark("deny").when(!busy, |x| {
                        x.on_click(once(cx.listener(move |this, _, _, cx| {
                            this.decide_approval(&reject, false, cx)
                        })))
                    }))
                    .child(
                        dark(
                            "allow",
                            if busy { "提交中…" } else { "允许一次" },
                            !busy && !waiting,
                        )
                        .mark("allow")
                        .when(!busy && !waiting, |x| {
                            x.on_click(once(cx.listener(move |this, _, _, cx| {
                                this.decide_approval(&allow, true, cx)
                            })))
                        }),
                    ),
            )
    }
}

/// What somebody has to read before they decide. It can be higher than there is
/// room for. No scrollbar is drawn, so it says when there is more.
fn scrolls(body: Stateful<Div>, scroll: &ScrollHandle) -> Div {
    let here = scroll.clone();
    let hint = move |bounds: Bounds<Pixels>, w: &mut Window, cx: &mut App| {
        // The body comes first, so its height is known.
        let below = here.max_offset().y + here.offset().y > px(1.);
        below.then(|| {
            let text = small("下面还有内容，请滚动查看").text_color(rgb(ORANGE));
            let hint = row().size_full().px_5().bg(white()).child(text);
            // A click is not for what it covers.
            let hint = hint.block_mouse_except_scroll();
            let mut hint = hint.mark("more-below").into_any_element();
            hint.prepaint_as_root(bounds.origin, bounds.size.into(), w, cx);
            hint
        })
    };
    let draw = |_, hint: Option<AnyElement>, w: &mut Window, cx: &mut App| {
        if let Some(mut hint) = hint {
            hint.paint(w, cx);
        }
    };
    let body = body.overflow_y_scroll().track_scroll(scroll);
    col().relative().min_h_0().child(body).child(
        canvas(hint, draw)
            .absolute()
            .bottom_0()
            .left_0()
            .w_full()
            .h(px(24.)),
    )
}
fn strip(label: &'static str, busy: bool) -> Div {
    row()
        .h(px(36.))
        .px_5()
        .rounded_t(px(19.))
        .bg(rgb(0xfef3e2))
        .text_size(px(13.))
        .text_color(rgb(ORANGE))
        .child(
            div()
                .size(px(7.))
                .rounded_full()
                .bg(rgb(if busy { BLUE } else { 0xf59e0b })),
        )
        .child(label)
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use crate::{
        calls::{Call, Status},
        harness::{Job, Update},
        screens::{Stage, placed, record},
    };
    use serde_json::{Value, json};
    use std::sync::{Arc, mpsc::Receiver};

    /// What the Harness writes down before it asks for an approval.
    fn asked(seq: u64, tool: &str) -> Update {
        let data = json!({"id":"q","callId":"c","toolName":tool,"reason":"?"});
        record(seq, "approval/asked", data)
    }
    /// The request for the record 900_002.
    fn approval(event: &str, tool: &str) -> Update {
        let request = json!({"type":"waterfall","event":"approval/request","eventId":event,
            "agentId":"test","request":{"callId":"c","toolName":tool}});
        placed(Update::Interaction(request), 900_002)
    }
    /// What was decided since the last call.
    fn sent(jobs: &Receiver<Job>) -> Vec<Value> {
        let jobs = jobs.try_iter().filter_map(|job| match job {
            Job::Call("$events/result", _, args) => Some(args["outcome"]["value"].clone()),
            _ => None,
        });
        jobs.collect()
    }
    /// A call can hold a whole file, and a card is drawn many times.
    #[test]
    fn an_approval_reads_its_call_once() {
        let (mut stage, _jobs) = Stage::alone();
        let args = json!({"file_path":"a","content":"x".repeat(9000)});
        stage.call("write", args, None);
        stage.tell(asked(900_002, "write"));
        stage.tell(approval("a", "write"));
        let drawn = |stage: &mut Stage| {
            assert!(stage.shows("full-request"));
            stage.act(|app, _, _| app.desk.request.clone().unwrap().lines.get().cloned())
        };
        let first = drawn(&mut stage).unwrap();
        assert!(Arc::ptr_eq(&first, &drawn(&mut stage).unwrap()));
    }
    /// Coloring a file can take a second. Until the request is on screen, it
    /// can be refused, but not allowed.
    #[test]
    fn a_request_is_on_screen_before_it_can_be_allowed() {
        let waiting = || {
            let (mut stage, jobs) = Stage::alone();
            stage.slow();
            stage.call(
                "write",
                json!({"file_path":"a.rs","content":"fn a() {}"}),
                None,
            );
            stage.tell(asked(900_002, "write"));
            stage.hear(approval("a", "write"));
            assert!(stage.shows("laying-out"));
            (stage, jobs)
        };
        // As if it took longer than everything that follows.
        let forever = |stage: &mut Stage| {
            stage.poke(|app, _, _| app.desk.request.as_mut().unwrap().lines = Default::default());
        };
        let (mut stage, jobs) = waiting();
        forever(&mut stage);
        stage.click("approval");
        stage.key("enter");
        stage.click("allow");
        assert!(sent(&jobs).is_empty(), "nobody has seen it");
        stage.click("deny");
        assert_eq!(sent(&jobs), ["rejected"]);
        let (mut stage, jobs) = waiting();
        stage.act(|_, _, _| ());
        assert!(!stage.shows("laying-out"), "it is done by now");
        stage.click("allow");
        assert_eq!(sent(&jobs), ["allowed-once"]);
    }
    const DENY: &str = "选中卡片后可按 Esc 拒绝";
    const BOTH: &str = "选中卡片后可按 Enter 允许、Esc 拒绝";
    /// The call comes from another stream. Without it, nobody knows what is
    /// allowed, however long it takes.
    #[test]
    fn an_approval_waits_for_its_call() {
        let (mut stage, jobs) = Stage::alone();
        let args = json!({"file_path":"a.toml","content":"x = 2"}).to_string();
        let call = json!({"callId":"c","name":"write","arguments":args});
        let arrives = |stage: &mut Stage| {
            let call = record(900_001, "tool/call", call.clone());
            for mut update in [call, asked(900_002, "write")] {
                if let Update::Event(epoch, ..) = &mut update {
                    *epoch = stage.act(|app, _, _| app.epoch);
                }
                stage.tell(update);
            }
        };
        // This one names the call, and not what it does.
        stage.tell(asked(900_000, "write"));
        stage.tell(approval("a", "write"));
        let blocked = |stage: &mut Stage, hint: &str| {
            for name in ["laying-out", "unread-call", "request-web"] {
                let late = name != "laying-out";
                assert_eq!(stage.shows(name), late == (hint == "unread-call"), "{name}");
            }
            assert!(stage.shows(DENY) && !stage.shows(BOTH));
            assert!(!stage.shows("full-request"));
            stage.click("approval");
            stage.key("enter");
            stage.click("allow");
            assert!(sent(&jobs).is_empty(), "nobody has seen it");
        };
        let wait = |stage: &mut Stage| {
            stage.cx.advance_clock(super::READING);
            stage.act(|_, _, _| ());
        };
        let again = |stage: &mut Stage| {
            for session in ["other", "test"] {
                stage.act(|app, w, cx| app.select(session.into(), w, cx));
            }
            let epoch = stage.act(|app, _, _| app.epoch);
            stage.tell(Update::Snapshot(epoch, Default::default(), json!({})));
        };
        // It arrives in time or late, and is allowed at once or after its
        // history was read again, with the button or the key.
        for case in 0..8 {
            let [late, reread, key] = [1, 2, 4].map(|bit| case & bit > 0);
            blocked(&mut stage, "laying-out");
            if late {
                wait(&mut stage);
                blocked(&mut stage, "unread-call");
            }
            arrives(&mut stage);
            assert!(stage.shows("full-request") && stage.shows("approval-lines"));
            assert!(!stage.shows("laying-out") && !stage.shows("unread-call"));
            assert!(stage.shows(BOTH) && !stage.shows(DENY));
            if reread {
                again(&mut stage);
                blocked(&mut stage, "laying-out");
                arrives(&mut stage);
            }
            if key {
                stage.key("enter");
            } else {
                stage.click("allow");
            }
            assert_eq!(sent(&jobs), ["allowed-once"], "case {case}");
            stage.act(|app, _, _| app.approvals.items.clear());
            again(&mut stage);
            stage.tell(approval(&format!("after {case}"), "write"));
        }
        // It can be refused at any time.
        wait(&mut stage);
        stage.click("deny");
        assert_eq!(sent(&jobs), ["rejected"]);
        stage.act(|app, _, _| app.approvals.items.clear());
        stage.tell(approval("d", "write"));
        wait(&mut stage);
        blocked(&mut stage, "unread-call");
        stage.key("escape");
        assert_eq!(sent(&jobs), ["rejected"]);
    }
    /// A result can be long. It is read when it is new, and not with all the
    /// other news.
    #[test]
    fn an_answer_is_compared_with_new_results_only() {
        let (mut stage, _jobs) = Stage::alone();
        let request = json!({"type":"waterfall","event":"user-questions/request","eventId":"e",
            "agentId":"test","request":{"questions":[{"id":"q","question":"?"}],
                "wait":{"callId":"c"}}});
        stage.tell(placed(Update::Interaction(request), 900_000));
        stage.act(|app, _, _| app.desk.asks[0].write("typed"));
        stage.tell(Update::Answered(
            "window".into(),
            "e".into(),
            Ok(Value::Null),
        ));
        let answer = json!({"answers":[{"id":"q","selected":[],"custom":"typed"}]}).to_string();
        // Only somebody who looks sees this.
        stage.act(|app, _, _| {
            let mut call = Call::new("c", "ask_user_question", "", 1, 1);
            call.status = Status::Done;
            call.results = vec![(900_001, answer.as_str().into())];
            app.timeline.calls.merge(call);
        });
        let ended = |id: &str| {
            let message = json!({"toolCallId":id,"content":[{"type":"text","text":answer}]});
            ("tool/result", json!({"message":message}))
        };
        let starts = |id: &str| {
            let data = json!({"callId":id,"name":"bash","arguments":"{}"});
            ("tool/call", data)
        };
        for (at, (kind, data), left) in [
            (1, ("user/message", json!({"content":[]})), 1),
            (2, starts("c"), 1),
            (3, ended("d"), 1),
            (4, ended("c"), 0),
        ] {
            stage.tell(record(900_000 + at, kind, data));
            assert_eq!(stage.act(|app, _, _| app.desk.answered.len()), left, "{at}");
        }
    }
    /// Some models write nothing at all for a tool that takes nothing. The
    /// reply of the model has the call before it starts.
    #[test]
    fn a_call_without_arguments_can_be_allowed() {
        let started = |args: &str| {
            let call = json!({"callId":"c","name":"refresh","arguments":args});
            record(900_001, "tool/call", call)
        };
        let written = |args: &str| {
            let call = json!({"type":"tool-call","id":"c","name":"refresh","arguments":args});
            let message = json!({"id":"m","content":[call]});
            let data = json!({"turn":90,"step":1,"message":message});
            record(900_001, "assistant/message", data)
        };
        for update in [started(""), started("{}"), written(""), written("{}")] {
            let (mut stage, jobs) = Stage::alone();
            stage.tell(update);
            stage.tell(asked(900_002, "refresh"));
            stage.tell(approval("a", "refresh"));
            assert!(stage.shows("text refresh · 没有参数"));
            assert!(!stage.shows("laying-out") && !stage.shows("approval-lines"));
            stage.click("allow");
            assert_eq!(sent(&jobs), ["allowed-once"]);
        }
    }
    /// Nobody can judge what a card leaves out.
    #[test]
    fn a_card_has_everything_that_a_call_does() {
        let deep = "[".repeat(200) + &"]".repeat(200);
        let deep = format!(r#"{{"command":"rm -rf a","more":{deep}}}"#);
        let edit = r#"{"file_path":"a","old_string":"1","new_string":"2","replace_all":true}"#;
        for (tool, args, shown) in [
            // The Harness reads any depth.
            ("bash", &*deep, format!("运行命令 · \n{deep}")),
            // It takes other fields along, but does not run them.
            (
                "bash",
                r#"{"code":"ls","command":"rm -rf a"}"#,
                "运行命令 · rm -rf a\nrm -rf a".into(),
            ),
            (
                "run_code",
                r#"{"code":"remove()","command":"ls"}"#,
                "运行代码 · remove()\nremove()".into(),
            ),
            (
                "bash",
                r#"{"command":"rm -rf *","workdir":"/ho\u202eme","run_in_background":true}"#,
                "运行命令 · rm -rf *\n工作目录：/ho\\u{202e}me\n在后台运行\nrm -rf *".into(),
            ),
            (
                "edit",
                edit,
                "编辑文件 · a\n替换所有相同的内容\n1\n2".into(),
            ),
            (
                "write",
                r#"{"file_path":"a","content":""}"#,
                "写入文件 · a\n写入后文件为空".into(),
            ),
        ] {
            let (mut stage, _jobs) = Stage::alone();
            let call = json!({"callId":"c","name":tool,"arguments":args});
            stage.tell(record(900_001, "tool/call", call));
            stage.tell(asked(900_002, tool));
            stage.tell(approval("a", tool));
            stage.act(|app, _, _| {
                let request = app.desk.request.as_ref().unwrap();
                let lines = request.lines.get().unwrap().lines.iter();
                let lines = lines.map(|line| line.text.to_string());
                let card = std::iter::once(request.tool.to_string()).chain(lines);
                assert_eq!(card.collect::<Vec<_>>().join("\n"), shown);
            });
        }
    }
    /// The same for a plan, which can hold long code as well.
    #[test]
    fn a_plan_is_on_screen_before_it_can_be_approved() {
        let (mut stage, jobs) = Stage::alone();
        stage.slow();
        stage.hear(Update::Interaction(
            json!({"type":"waterfall","event":"user-questions/request","eventId":"e",
            "agentId":"test","request":{"questions":[{"id":"q","question":"?",
                "detail":"# 步&#x202e;骤","intent":{"kind":"plan-review","approve":"ok"},
                "options":[{"label":"ok"}]}],"wait":{"callId":"c"}}}),
        ));
        assert!(stage.shows("laying-out"));
        let answers = || {
            let jobs = jobs.try_iter();
            jobs.filter(|job| matches!(job, Job::Call("$events/result", ..)))
                .count()
        };
        stage.poke(|app, _, _| app.desk.detail.as_mut().unwrap().1 = Default::default());
        stage.click("approve-plan");
        assert_eq!(answers(), 0, "nobody has seen it");
        stage.poke(|app, _, _| app.desk.detail = None);
        stage.shows("");
        stage.act(|_, _, _| ());
        assert!(!stage.shows("laying-out"));
        let at = stage.place("approve-plan").center();
        stage.early_click_at(at, |app, _, _| app.desk.detail = None);
        assert_eq!(answers(), 0, "it is gone again");
        let plan = stage.act(|app, _, _| {
            let (_, blocks) = app.desk.detail.as_ref().unwrap();
            format!("{:?}", blocks.get())
        });
        assert!(plan.contains(r"步\\u{202e}骤"), "every character: {plan}");
        stage.click("approve-plan");
        assert_eq!(answers(), 1);
    }
    /// What belongs to a question can change the answer.
    #[test]
    fn a_question_is_on_screen_before_it_can_be_answered() {
        let waiting = |next: &[Value]| {
            let (mut stage, jobs) = Stage::alone();
            stage.slow();
            let first = json!({"id":"q","question":"?","detail":"# 步骤",
                "options":[{"label":"yes (Recommended)"},{"label":"no"}]});
            let questions = [&[first], next].concat();
            stage.hear(Update::Interaction(
                json!({"type":"waterfall","event":"user-questions/request","eventId":"e",
                "agentId":"test","request":{"questions":questions}}),
            ));
            assert!(stage.shows("laying-out"));
            (stage, jobs)
        };
        let answers = |jobs: &Receiver<Job>| {
            let jobs = jobs.try_iter();
            jobs.filter(|job| matches!(job, Job::Call("$events/result", ..)))
                .count()
        };
        // As if it took longer than everything that follows.
        let slow = |stage: &mut Stage| {
            stage.poke(|app, _, _| app.desk.detail.as_mut().unwrap().1 = Default::default());
        };
        let (mut stage, jobs) = waiting(&[]);
        slow(&mut stage);
        stage.click("choice-1");
        let chosen = stage.act(|app, _, _| app.desk.asks[0].draft().selected.clone());
        assert_eq!(chosen, [0], "nobody has seen what it is about");
        stage.click("submit-answer");
        stage.click("skip-question");
        stage.click("answer-text");
        stage.key("enter");
        assert_eq!(answers(&jobs), 0);
        // The last question answers all of them, also what was passed by.
        let (mut stage, jobs) = waiting(&[json!({"id":"r","question":"!"})]);
        slow(&mut stage);
        for name in ["next-question", "skip-question"] {
            stage.click(name);
            assert_eq!(stage.act(|app, _, _| app.desk.asks[0].index), 0, "{name}");
        }
        stage.poke(|app, _, _| app.desk.detail = None);
        stage.act(|_, _, _| ());
        stage.click("next-question");
        stage.click("previous-question");
        stage.click("next-question");
        stage.click("answer-text");
        stage.write("ok");
        stage.click("submit-answer");
        assert_eq!(answers(&jobs), 1);
        // It can be gone again when a click arrives.
        for name in ["choice-1", "next-question", "skip-question"] {
            let (mut stage, _jobs) = waiting(&[json!({"id":"r","question":"!"})]);
            stage.act(|_, _, _| ());
            let at = stage.place(name).center();
            stage.early_click_at(at, |app, _, _| app.desk.detail = None);
            assert_eq!(stage.act(|app, _, _| app.desk.asks[0].index), 0, "{name}");
            stage.click(name);
            assert_eq!(stage.act(|app, _, _| app.desk.asks[0].index), 1, "{name}");
        }
        // Enter can also come right before it is on screen.
        for early in [true, false] {
            let (mut stage, jobs) = waiting(&[]);
            stage.poke(|app, w, cx| app.ask_input.update(cx, |input, cx| input.focus(w, cx)));
            stage.act(|_, _, _| ());
            if !early {
                stage.draw();
            }
            stage.early_key("enter");
            assert_eq!(answers(&jobs), usize::from(!early));
        }
    }
}
