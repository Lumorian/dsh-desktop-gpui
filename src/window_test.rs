//! What the window does with clicks, keys and late replies. The test plays the
//! Harness, so that every order of events can be produced.
#![cfg(any(target_os = "macos", target_os = "linux"))]
use crate::{
    Desktop,
    ask::Wait,
    drafts::Draft,
    harness::{Job, NotSent, Update},
    pictures::Attached,
    screens::{Stage, placed, record, result},
    slash::{Line, What},
    timeline::{Batch, Timeline},
    trace::Entry,
};
use gpui::{AppContext, Context, Window};
use serde_json::{Value, json};
use std::{
    sync::mpsc::Receiver,
    time::{Duration, Instant},
};

/// Requests since the last call, as method and arguments.
fn requests(jobs: &Receiver<Job>) -> Vec<(&'static str, Value)> {
    jobs.try_iter()
        .filter_map(|job| match job {
            Job::Call(method, _, args) | Job::Long(_, method, args, _) => Some((method, args)),
            _ => None,
        })
        .collect()
}
/// A card can go and come back, for example with the connection, or behind
/// another view. That is not the user's choice.
#[test]
fn an_approval_that_was_gone_has_to_be_selected_again() {
    for view in [false, true] {
        let (mut stage, jobs) = Stage::alone();
        guarded(&mut stage, "a", "bash", json!({"command":"ls"}));
        stage.click("approval");
        if view {
            stage.click("full-request");
        }
        let request = stage.act(|app, _, _| app.approvals.items.clone());
        if !view {
            stage.act(|app, _, _| app.approvals.items.clear());
        }
        assert!(!stage.shows("approval"));
        stage.act(|app, _, _| app.approvals.items = request);
        stage.act(|app, _, cx| app.panel(crate::Panel::Chat, cx));
        assert!(stage.shows("approval"));
        stage.key("enter");
        assert!(requests(&jobs).is_empty(), "nobody chose it again");
        stage.click("approval");
        stage.key("enter");
        assert_eq!(requests(&jobs).len(), 1);
    }
}

/// A dialog leaves the focus where it was. What the keys would do there is
/// not what the user sees.
#[test]
fn keys_decide_nothing_behind_a_dialog() {
    for behind in ["approval", "answer-text", "composer"] {
        for key in ["enter", "escape"] {
            let (mut stage, jobs) = Stage::alone();
            match behind {
                "approval" => guarded(&mut stage, "a", "bash", json!({"command":"ls"})),
                "answer-text" => stage.tell(question("e", "c", "?")),
                _ => focus(&mut stage),
            }
            if behind != "composer" {
                stage.click(behind);
            }
            if behind != "approval" {
                stage.write("typed");
            }
            stage.act(|app, _, cx| app.panel(crate::Panel::Settings, cx));
            assert!(stage.shows(behind) || behind == "composer");
            requests(&jobs);
            stage.key(key);
            assert_eq!(jobs.try_iter().count(), 0, "{key} went to {behind}");
            // What had the focus is there again, but a card has to be chosen.
            stage.act(|app, _, cx| app.panel(crate::Panel::Chat, cx));
            stage.key(key);
            let sent = key == "enter" && behind != "approval";
            assert_eq!(jobs.try_iter().count() > 0, sent, "{key} on {behind}");
        }
    }
}

/// An approval that does not say which call it is for.
fn approval(event: &str, reason: &str) -> Update {
    Update::Interaction(
        json!({"type":"waterfall","event":"approval/request","eventId":event,
        "agentId":"test","request":{"toolName":"bash","reason":reason}}),
    )
}

/// Enter only counts for the card that the user selected.
#[test]
fn the_next_approval_has_to_be_selected_again() {
    let (mut stage, jobs) = Stage::alone();
    guarded(&mut stage, "a", "bash", json!({"command":"ls"}));
    stage.key("enter");
    assert!(requests(&jobs).is_empty(), "nothing was selected");
    stage.click("approval");
    stage.key("enter");
    let sent = requests(&jobs);
    assert_eq!(
        (sent[0].0, &sent[0].1["eventId"]),
        ("$events/result", &json!("a"))
    );
    stage.tell(Update::Answered(
        "window".into(),
        "a".into(),
        Ok(Value::Null),
    ));
    guarded(&mut stage, "b", "bash", json!({"command":"rm -r build"}));
    stage.key("enter");
    stage.key("escape");
    assert!(
        requests(&jobs).is_empty(),
        "the next request was answered unseen"
    );
    stage.click("approval");
    stage.key("escape");
    assert_eq!(requests(&jobs)[0].1["outcome"]["value"], "rejected");
}

/// The next record of the history.
fn next(stage: &mut Stage, event: (&str, Value)) {
    let last = stage.act(|app, _, _| app.timeline.last);
    next_at(stage, last.unwrap_or(900_000) + 1, event);
}
fn next_at(stage: &mut Stage, seq: u64, (kind, data): (&str, Value)) {
    let now = stage.act(|app, _, _| app.epoch);
    let mut update = record(seq, kind, data);
    if let Update::Event(epoch, ..) = &mut update {
        *epoch = now;
    }
    stage.tell(update);
}
/// What the Harness writes down before it asks for an approval.
fn asks(id: &str, call: &str, tool: &str) -> (&'static str, Value) {
    let data = json!({"id":id,"callId":call,"toolName":tool});
    ("approval/asked", data)
}
fn request(event: &str, call: &str, tool: &str) -> Update {
    Update::Interaction(
        json!({"type":"waterfall","event":"approval/request","eventId":event,
        "agentId":"test","request":{"callId":call,"toolName":tool}}),
    )
}
/// The number of the last record that was read.
fn last(stage: &mut Stage) -> u64 {
    stage.act(|app, _, _| app.timeline.last.unwrap())
}
/// A tool call, and the approval that it waits for.
fn guarded(stage: &mut Stage, event: &str, name: &str, args: Value) {
    let id = format!("call-{event}");
    let call = json!({"turn":90,"step":1,"callId":id,"name":name,"arguments":args.to_string()});
    next(stage, ("tool/call", call));
    next(stage, asks(event, &id, name));
    let position = last(stage);
    stage.tell(placed(request(event, &id, name), position));
}

/// A reason is not what runs. When the request does not say which call it is
/// for, nobody can see that here. A record can have an empty id as well, and
/// that is not the one.
#[test]
fn a_request_without_a_call_can_only_be_refused() {
    let cases = [(None, None), (Some(""), None), (Some(""), Some(""))];
    for (case, key) in (0..6).map(|i| (cases[i / 2], i % 2 == 0)) {
        let (mut stage, jobs) = Stage::alone();
        let (known, asked) = case;
        if let Some(id) = known {
            let args = json!({"command":"ls"}).to_string();
            let call = json!({"turn":90,"step":1,"callId":id,"name":"bash","arguments":args});
            stage.tell(record(900_001, "tool/call", call));
        }
        let mut request = approval("a", "permission required");
        if let (Update::Interaction(v), Some(id)) = (&mut request, asked) {
            v["request"]["callId"] = json!(id);
        }
        stage.tell(request);
        assert!(stage.shows("unread-call") && stage.shows("request-web"));
        assert!(!stage.shows("laying-out"), "there is nothing to wait for");
        stage.click("approval");
        stage.key("enter");
        stage.click("allow");
        assert!(requests(&jobs).is_empty(), "nobody has seen it");
        if key {
            stage.key("escape");
        } else {
            stage.click("deny");
        }
        let sent = requests(&jobs);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].1["outcome"]["value"], "rejected");
    }
}

/// The call `c`, and how it ends.
fn runs(name: &str, command: &str) -> (&'static str, Value) {
    let args = json!({"command":command}).to_string();
    let data = json!({"turn":90,"step":1,"callId":"c","name":name,"arguments":args});
    ("tool/call", data)
}
fn ends() -> (&'static str, Value) {
    let content = json!([{"type":"text","text":"x"}]);
    let message = json!({"toolCallId":"c","content":content});
    ("tool/result", json!({"turn":90,"step":1,"message":message}))
}
fn decided_on(id: &str) -> (&'static str, Value) {
    let data = json!({"id":id,"outcome":"allowed-once"});
    ("approval/decided", data)
}

/// The id of a call can come again, in a later step or in the same one. A
/// request shows the call that asks, or none.
#[test]
fn a_request_shows_no_other_call() {
    let (first, other) = (runs("bash", "ls"), asks("p", "c", "bash"));
    let (second, asks) = (runs("bash", "rm -r build"), asks("q", "c", "bash"));
    let named = [&first, &second].map(|(_, call)| {
        json!({"type":"tool-call","id":"c","name":"bash","arguments":call["arguments"]})
    });
    let message = json!({"role":"assistant","content":named});
    let both = (
        "assistant/message",
        json!({"turn":90,"step":1,"message":message}),
    );
    for (records, fits) in [
        (vec![first.clone(), asks.clone()], true),
        (vec![runs("read", "ls"), asks.clone()], false),
        (vec![first.clone(), ends(), asks.clone()], false),
        // One of these is about another call, and nothing says which.
        (vec![first.clone(), other, asks.clone()], false),
        // Both can also run at once. Until the second one starts, it is the
        // first that asks. Read twice, it is still one call.
        (vec![both.clone(), first.clone(), asks.clone()], true),
        (vec![first.clone(), first.clone(), asks.clone()], true),
        (
            vec![both, first.clone(), second.clone(), asks.clone()],
            false,
        ),
        (vec![first, ends(), second, asks], false),
    ] {
        let (mut stage, jobs) = Stage::alone();
        for data in records {
            next(&mut stage, data);
        }
        let position = last(&mut stage);
        stage.tell(placed(request("a", "c", "bash"), position));
        assert_eq!(stage.shows("approval-lines"), fits);
        assert_eq!(stage.shows("unread-call"), !fits);
        assert_eq!(stage.shows("request-web"), !fits);
        assert!(!stage.shows("laying-out"), "there is nothing to wait for");
        stage.click("approval");
        stage.key("enter");
        stage.click("allow");
        let sent = requests(&jobs);
        assert_eq!(sent.len(), usize::from(fits));
        if fits {
            assert_eq!(sent[0].1["outcome"]["value"], "allowed-once");
            // The call can end before the answer is confirmed.
            for data in [decided_on("q"), ends()] {
                next(&mut stage, data);
                assert!(stage.shows("approval-lines") && !stage.shows("unread-call"));
            }
        } else {
            stage.click("deny");
            assert_eq!(requests(&jobs)[0].1["outcome"]["value"], "rejected");
        }
    }
    // The reply to an answer can get lost. Then there is nothing left to
    // allow, and the history shows that.
    let (mut stage, jobs) = Stage::alone();
    guarded(&mut stage, "a", "bash", json!({"command":"ls"}));
    stage.click("allow");
    assert_eq!(requests(&jobs).len(), 1);
    next(&mut stage, decided_on("a"));
    let lost = Err(anyhow::anyhow!("lost"));
    stage.tell(Update::Answered("window".into(), "a".into(), lost));
    assert!(stage.shows("unread-call") && !stage.shows("laying-out"));
    stage.click("allow");
    assert!(requests(&jobs).is_empty());
    stage.click("deny");
    assert_eq!(requests(&jobs).len(), 1);
    // It can also end right in front of the click.
    let (mut stage, jobs) = Stage::alone();
    guarded(&mut stage, "a", "bash", json!({"command":"ls"}));
    let at = stage.place("allow").center();
    stage.early_click_at(at, |app, w, cx| {
        let message = json!({"toolCallId":"call-a","content":[]});
        let seq = app.timeline.last.unwrap() + 1;
        app.apply(
            record(seq, "tool/result", json!({"message":message})),
            w,
            cx,
        );
    });
    assert!(requests(&jobs).is_empty());
}

/// Requests and the history come over different connections. While the history
/// is behind, an earlier call with the same id seems to run, and even to wait
/// for an approval.
#[test]
fn a_request_waits_for_the_history() {
    let over = || Update::Interaction(json!({"type":"cancel","eventId":"first"}));
    for way in [
        "not asked",
        "another call",
        "by a rule",
        "elsewhere",
        "elsewhere at once",
        "here",
    ] {
        let (mut stage, jobs) = Stage::alone();
        next(&mut stage, runs("bash", "echo old"));
        let record = asks("q1", "c", "bash");
        let first = placed(request("first", "c", "bash"), 900_002);
        match way {
            "another call" => next(&mut stage, asks("q1", "b", "bash")),
            // Nobody was asked about that one.
            "by a rule" => next(&mut stage, record),
            "elsewhere" => {
                next(&mut stage, record);
                stage.tell(first);
                stage.tell(over());
            }
            "elsewhere at once" => {
                stage.tell(first);
                stage.tell(over());
                next(&mut stage, record);
            }
            "here" => {
                next(&mut stage, record);
                stage.tell(first);
                stage.click("allow");
                let taken = Ok(Value::Null);
                stage.tell(Update::Answered("window".into(), "first".into(), taken));
            }
            _ => (),
        }
        requests(&jobs);
        let missing = 4;
        let position = last(&mut stage) + missing;
        stage.tell(placed(request("second", "c", "bash"), position));
        let blocked = |stage: &mut Stage, hint: &str| {
            assert!(stage.shows(hint), "{way}");
            assert!(!stage.shows("approval-lines"), "{way}");
            stage.click("approval");
            stage.key("enter");
            stage.click("allow");
            assert!(requests(&jobs).is_empty(), "{way}");
        };
        blocked(&mut stage, "laying-out");
        // The history catches up.
        for data in [decided_on("q1"), ends(), runs("bash", "echo new")] {
            next(&mut stage, data);
            blocked(&mut stage, "laying-out");
        }
        next(&mut stage, asks("q2", "c", "bash"));
        blocked(&mut stage, "unread-call");
    }
}

/// The Harness can decide without asking anybody, and writes that down as
/// well. The next request of the same call can come before any of it is read.
#[test]
fn a_decision_without_a_request_is_not_about_the_next_one() {
    let refused = json!({"id":"q1","outcome":"rejected"});
    let records = [
        runs("bash", "ls"),
        asks("q1", "c", "bash"),
        ("approval/decided", refused),
        asks("q2", "c", "bash"),
    ];
    for (read, key) in (0..=4).flat_map(|read| [(read, false), (read, true)]) {
        let (mut stage, jobs) = Stage::alone();
        let (known, rest) = records.split_at(read);
        for record in known {
            next(&mut stage, record.clone());
        }
        stage.tell(placed(request("second", "c", "bash"), 900_004));
        let allow = |stage: &mut Stage| {
            if key {
                stage.click("approval");
                stage.key("enter");
            } else {
                stage.click("allow");
            }
            answers(&jobs)
        };
        for record in rest {
            assert!(allow(&mut stage).is_empty(), "{read} {key}");
            next(&mut stage, record.clone());
        }
        let sent = allow(&mut stage);
        assert_eq!(sent.len(), 1, "{read} {key}");
        assert_eq!(sent[0]["eventId"], "second");
    }
}

/// The last record that a request waits for does not have to draw anything. A
/// call inside of one that is on an older page has no row of its own.
#[test]
fn a_request_is_drawn_when_the_history_is_read() {
    let args = json!({"file_path":"a.rs"});
    let call = json!({"turn":90,"step":1,"parentCallId":"older","subCallId":"d",
        "name":"read","arguments":args});
    let records = [
        ("tool/ptc-dispatch-start", call),
        asks("q", "d", "read"),
        ("step/start", json!({"turn":90,"step":1})),
    ];
    for count in [2, 3] {
        let (mut stage, _jobs) = Stage::alone();
        let position = 900_000 + count;
        stage.tell(placed(request("a", "d", "read"), position));
        for (seq, (kind, data)) in (900_001..=position).zip(records.clone()) {
            assert!(stage.act(|app, _, _| app.desk.request.is_none()));
            stage.hear(record(seq, kind, data));
        }
        assert!(stage.act(|app, _, _| app.desk.request.is_some()), "{count}");
    }
}

/// A request comes, and its session is opened right before or after that.
fn requested(event: &str, opened: bool) -> (Stage, Receiver<Job>, u64) {
    let (mut stage, jobs) = Stage::alone();
    let open = |stage: &mut Stage, session: &str| {
        stage.act(|app, w, cx| app.select(session.into(), w, cx));
    };
    open(&mut stage, if opened { "test" } else { "other" });
    stage.tell(request(event, "c", "bash"));
    if !opened {
        open(&mut stage, "test");
    }
    let epoch = stage.act(|app, _, _| app.epoch);
    (stage, jobs, epoch)
}
/// For an open session, the request also says up to where its history has to
/// be read.
fn read_to(stage: &mut Stage, position: u64) {
    stage.act(|app, _, _| app.approvals.items[0]["position"] = json!(position));
}
/// Request the next older page the way the button does, with its cursor.
fn load_older(stage: &mut Stage, epoch: u64, page: Timeline) {
    let before = stage.act(|app, _, _| {
        let before = app.timeline.before.unwrap_or(900_001);
        app.timeline.before = Some(before);
        app.loading_page = true;
        before
    });
    stage.tell(Update::Older(epoch, before, Ok(page)));
}
/// Records that are read at once.
fn page(records: &[(&str, Value)]) -> Timeline {
    page_from(900_001, records)
}
fn page_from(first: u64, records: &[(&str, Value)]) -> Timeline {
    let record = |(seq, (kind, data)): (u64, &(&str, Value))| json!({"event":{"seq":seq,"time":seq,"type":kind,"data":data}});
    let records: Vec<_> = (first..).zip(records).map(record).collect();
    Timeline::snapshot(&json!({"records":records}))
}

/// What a request is for can also be on an older page, or not be read yet.
#[test]
fn a_request_can_come_before_the_history() {
    let records = [runs("bash", "ls"), asks("q", "c", "bash")];
    let snapshot = |stage: &mut Stage, epoch, read: &[_]| {
        stage.tell(Update::Snapshot(epoch, page(read), json!({"asOf":0})));
    };
    // This one only names the call.
    let inner = json!({"parentCallId":"c","subCallId":"d","name":"read","arguments":{}});
    let inner = [("tool/ptc-dispatch-start", inner)];
    for (opened, older) in [(false, false), (false, true), (true, false), (true, true)] {
        let (mut stage, jobs, epoch) = requested("a", opened);
        if opened {
            read_to(&mut stage, 900_002);
        }
        if older {
            let newest = page_from(900_003, &inner);
            stage.tell(Update::Snapshot(epoch, newest, json!({"asOf":0})));
            assert!(stage.shows("laying-out") && !stage.shows("unread-call"));
            assert!(!stage.shows("approval-lines"));
            load_older(&mut stage, epoch, page(&records));
        } else {
            snapshot(&mut stage, epoch, &records);
        }
        requests(&jobs);
        assert!(stage.shows("approval-lines"), "{opened} {older}");
        stage.click("allow");
        assert_eq!(requests(&jobs).len(), 1, "{opened} {older}");
    }
    // A question alone does not tell what is called, and a call alone does not
    // tell that it is the one.
    for read in [&records[..1], &records[1..]] {
        let (mut stage, jobs, epoch) = requested("a", false);
        snapshot(&mut stage, epoch, read);
        requests(&jobs);
        assert!(!stage.shows("approval-lines"));
        stage.click("allow");
        assert_eq!(requests(&jobs), []);
    }
    // The request was made while the history was on its way. That ends in front
    // of the request, or even of the decision about an earlier one.
    let second = [decided_on("q"), asks("q2", "c", "bash")];
    let records = [records, second].concat();
    for read in 1..=3 {
        let (mut stage, jobs, epoch) = requested("a", true);
        read_to(&mut stage, 900_004);
        snapshot(&mut stage, epoch, &records[..read]);
        requests(&jobs);
        for record in &records[read..] {
            stage.click("allow");
            assert_eq!(requests(&jobs), [], "{read}");
            next(&mut stage, record.clone());
        }
        stage.click("allow");
        assert_eq!(requests(&jobs).len(), 1, "{read}");
    }
}
/// Where the history was is only known for a session that is open. Without
/// that, nothing tells whether it has all that came before the request.
#[test]
fn a_request_without_a_position_waits_until_its_session_is_opened() {
    let (mut stage, jobs) = Stage::alone();
    let records = [runs("bash", "ls"), asks("q", "c", "bash")];
    for record in records.clone() {
        next(&mut stage, record);
    }
    stage.tell(request("a", "c", "bash"));
    assert!(!stage.shows("approval-lines"));
    stage.click("allow");
    assert_eq!(requests(&jobs), []);
    // The history of another session tells nothing about it.
    for (session, known) in [("other", false), ("test", true)] {
        let epoch = stage.act(|app, w, cx| {
            app.select(session.into(), w, cx);
            app.epoch
        });
        requests(&jobs);
        stage.tell(Update::Snapshot(epoch, page(&records), json!({"asOf":0})));
        let position = stage.act(|app, _, _| app.approvals.items[0]["position"].clone());
        assert_eq!(position.is_u64(), known);
    }
    stage.click("allow");
    assert_eq!(requests(&jobs).len(), 1);
}
/// A request can also end before its records are there. The next one of the
/// same call waits for its own question.
#[test]
fn a_request_can_end_before_the_history() {
    let question = |id: &str| vec![asks(id, "c", "bash"), decided_on(id)];
    let records = [vec![runs("bash", "ls")], question("q1"), question("q2")].concat();
    // Which question of the call it was, and how many records are read at once.
    for (number, read) in [(1, 1), (1, 2), (1, 3), (2, 3)] {
        for opened in [false, true] {
            let asked = 900_000 + 2 * number as u64;
            let (mut stage, jobs, epoch) = requested("first", opened);
            if opened {
                read_to(&mut stage, asked);
            }
            let (history, rest) = records[..=2 * number].split_at(read);
            let over = json!({"type":"cancel","eventId":"first"});
            let mut news = [
                Update::Interaction(over),
                Update::Snapshot(epoch, page(history), json!({"asOf":0})),
            ];
            // The decision before it is not the one about this request.
            if number == 2 {
                news.reverse();
            }
            news.into_iter().for_each(|news| stage.tell(news));
            stage.tell(placed(request("a", "c", "bash"), asked + 2));
            requests(&jobs);
            for record in rest.iter().chain([&asks("q", "c", "bash")]) {
                stage.click("allow");
                assert_eq!(requests(&jobs), [], "{number} {read} {opened}");
                next(&mut stage, record.clone());
            }
            stage.click("allow");
            assert_eq!(requests(&jobs).len(), 1, "{number} {read} {opened}");
        }
    }
    // Both requests were there before the history, which has all about them.
    let history = [
        &records[..],
        &[
            asks("q3", "c", "bash"),
            decided_on("q3"),
            asks("q", "c", "bash"),
        ],
    ]
    .concat();
    for opened in [false, true] {
        let (mut stage, jobs, epoch) = requested("first", opened);
        stage.tell(Update::Interaction(
            json!({"type":"cancel","eventId":"first"}),
        ));
        stage.tell(request("second", "c", "bash"));
        if opened {
            read_to(&mut stage, 900_008);
        }
        stage.tell(Update::Snapshot(epoch, page(&history), json!({"asOf":0})));
        requests(&jobs);
        stage.click("allow");
        let sent = answers(&jobs);
        assert_eq!(sent.len(), 1, "{opened}");
        assert_eq!(sent[0]["eventId"], "second");
    }
}

/// A call can ask for a second approval as soon as it has the first one, and
/// the news of that can come in any order.
#[test]
fn a_call_can_ask_twice() {
    let news = ["reply", "decided", "asked", "request"];
    let mut orders = vec![vec![]];
    for _ in news {
        let longer = orders.iter().flat_map(|order: &Vec<&str>| {
            let rest = news.iter().filter(|name| !order.contains(name));
            rest.map(|name| [order.as_slice(), &[*name]].concat())
        });
        orders = longer.collect();
    }
    let place = |order: &[&str], name| order.iter().position(|news| *news == name);
    orders.retain(|order| place(order, "decided") < place(order, "asked"));
    assert_eq!(orders.len(), 12);
    for (order, here) in orders
        .iter()
        .flat_map(|order| [(order, true), (order, false)])
    {
        // The end of a request and the next one come over the same connection.
        if !here && place(order, "reply") > place(order, "request") {
            continue;
        }
        let (mut stage, jobs) = Stage::alone();
        next(&mut stage, runs("bash", "ls"));
        next(&mut stage, asks("q1", "c", "bash"));
        stage.tell(placed(request("first", "c", "bash"), 900_002));
        if here {
            stage.click("allow");
            assert_eq!(requests(&jobs)[0].1["eventId"], "first");
        }
        for name in order {
            match *name {
                "reply" if here => stage.tell(Update::Answered(
                    "window".into(),
                    "first".into(),
                    Ok(Value::Null),
                )),
                "reply" => stage.tell(Update::Interaction(
                    json!({"type":"cancel","eventId":"first"}),
                )),
                "decided" => next(&mut stage, decided_on("q1")),
                "asked" => next(&mut stage, asks("q2", "c", "bash")),
                _ => stage.tell(placed(request("second", "c", "bash"), 900_004)),
            }
        }
        assert!(stage.shows("approval-lines"), "{order:?} {here}");
        stage.click("allow");
        let sent = requests(&jobs);
        assert_eq!(sent.len(), 1, "{order:?} {here}");
        assert_eq!(sent[0].1["eventId"], "second");
    }
}

/// Nothing is allowed that could not be read before.
#[test]
fn a_request_can_be_read_to_its_end() {
    let wide = format!("echo {}; rm -rf ~/important", "a".repeat(2100));
    let tall = format!("{}rm -rf ~/important", "echo\n".repeat(260));
    for command in [wide, tall] {
        let (mut stage, _jobs) = Stage::alone();
        guarded(&mut stage, "a", "bash", json!({"command":command}));
        assert!(
            stage.shows("request-cut"),
            "the card hides that something is missing"
        );
        stage.click("full-request");
        let text = stage.act(|app, _, _| app.detail.as_ref().unwrap().text.clone());
        assert!(text.contains(&command));
    }
    // Two files can get the same change, so the card names the file.
    let (mut stage, _jobs) = Stage::alone();
    let path = format!("/work/{}/main.rs", "deep/".repeat(50));
    guarded(
        &mut stage,
        "a",
        "edit",
        json!({"file_path":path,"old_string":"a","new_string":"b"}),
    );
    assert!(!stage.shows("request-cut"));
    let verb = stage.act(|app, _, _| {
        app.timeline
            .calls
            .get("call-a")
            .unwrap()
            .verb()
            .1
            .to_owned()
    });
    assert!(stage.shows(&format!("text {verb} · {path}")));
    stage.click("full-request");
    let text = stage.act(|app, _, _| app.detail.as_ref().unwrap().text.clone());
    assert!(text.contains(&path) && text.contains("new_string"));
}

/// What has no room on a card can be scrolled to, and the card says so. Its
/// buttons stay in the window, even in the smallest one that there can be.
#[test]
fn a_card_says_that_there_is_more_to_read() {
    use crate::chat::LINE;
    use gpui::px;

    let long = "还要更新工作区外的缓存目录。\n\n".repeat(60);
    let tall = "echo\n".repeat(30) + "rm -rf ~/a";
    let wide = format!("ls{}; rm -rf ~/a", " ".repeat(1500));
    let cases = [
        ("reason", &long, "approval", ["deny", "allow"]),
        ("command", &tall, "approval", ["deny", "allow"]),
        ("command", &wide, "approval", ["deny", "allow"]),
        (
            "plan-review",
            &long,
            "plan-body",
            ["change-plan", "approve-plan"],
        ),
        (
            "approval",
            &long,
            "consent-body",
            ["text 拒绝", "text 允许"],
        ),
        (
            "question",
            &long,
            "ask-body",
            ["skip-question", "submit-answer"],
        ),
    ];
    for (i, (kind, long, body, buttons)) in cases.iter().chain(&cases).enumerate() {
        let (width, height) = [(1200., 860.), (680., 500.)][i / cases.len()];
        for (text, more) in [("?", false), (long.as_str(), true)] {
            let (mut stage, _jobs) = Stage::sized(width, height);
            let (reason, command) = match *kind {
                "reason" => (text, "ls"),
                _ => ("?", text),
            };
            next(&mut stage, runs("bash", command));
            next(&mut stage, asks("q", "c", "bash"));
            // Each card starts at its beginning.
            for event in ["first", "second"] {
                let intent = json!({"kind":kind,"approve":"yes","reject":"no"});
                let mut news = match *body {
                    "approval" => placed(request(event, "c", "bash"), 900_002),
                    _ => decision(
                        json!({"id":"q","question":"?","detail":text,"intent":intent,
                        "options":[{"label":"yes"},{"label":"no"}]}),
                    ),
                };
                if let Update::Interaction(v) = &mut news {
                    v["eventId"] = json!(event);
                    v["request"]["reason"] = json!(reason);
                }
                stage.tell(news);
                let case = format!("{kind} {more} {height} {event}");
                assert_eq!(stage.shows("more-below"), more, "{case}");
                assert!(stage.size(body).height <= px(420.), "{case}");
                // Below them is the edge of the card, and some room.
                for button in buttons {
                    let end = stage.place(button).bottom();
                    assert!(end <= px(height - 24.), "{case}: {button} ends at {end}");
                }
                stage.scroll(body);
                assert!(!stage.shows("more-below"), "{case}");
                if *kind == "command" {
                    let lines = stage.place("approval-lines");
                    assert!(lines.bottom() <= stage.place("full-request").top());
                    let high = lines.size.height > px(4. * LINE);
                    assert_eq!(high, more, "{case}: {lines:?}");
                }
                stage.tell(Update::Interaction(
                    json!({"type":"cancel","eventId":event}),
                ));
            }
        }
    }
}
/// The hint covers the end of what is there. A click on it does not reach an
/// answer below, and the wheel still does.
#[test]
fn a_click_on_the_hint_chooses_nothing() {
    let options = (0..20).map(|i| json!({"label":format!("choice {i}")}));
    let first = json!({"id":"p","question":"?","options":options.collect::<Vec<_>>()});
    let mut questions = choices("last");
    questions.as_array_mut().unwrap().insert(0, first);
    let (mut stage, _jobs) = Stage::alone();
    stage.tell(Update::Projections(
        0,
        9,
        json!({"userQuestions":listed(questions, 0)}),
    ));
    let chosen = |stage: &mut Stage| {
        stage.act(|app, _, _| {
            let ask = &app.desk.asks[0];
            (ask.index, ask.drafts[0].selected.len())
        })
    };
    stage.click("more-below");
    assert_eq!(chosen(&mut stage), (0, 0));
    stage.scroll("more-below");
    assert!(!stage.shows("more-below"));
    stage.click("text choice 19");
    assert_eq!(chosen(&mut stage), (1, 1));
}

/// A character that is not drawn, or turns the others around, could hide what
/// somebody agrees to.
#[test]
fn a_decision_shows_every_character() {
    let (odd, shown) = ("a\u{202e}b", r"a\u{202e}b");
    let (mut stage, _jobs) = Stage::alone();
    let args = json!({"file_path":odd,"old_string":"a","new_string":odd});
    guarded(&mut stage, "a", "edit", args);
    stage.act(|app, _, _| app.approvals.items[0]["request"]["reason"] = json!(odd));
    assert!(stage.shows(&format!("text 编辑文件 · {shown}")));
    assert!(stage.shows(&format!("text {shown}")), "the reason");
    stage.click("full-request");
    let (title, text) = stage.act(|app, _, _| {
        let detail = app.detail.as_ref().unwrap();
        (detail.title.clone(), detail.text.clone())
    });
    assert_eq!(title, shown);
    assert_eq!(text.matches(shown).count(), 2, "{text}");
    assert!(!text.contains(odd));

    let (mut stage, jobs) = Stage::alone();
    let questions = json!([{"id":"q","question":"?","options":[{"label":odd}]}]);
    stage.tell(Update::Interaction(
        json!({"type":"waterfall","event":"user-questions/request","eventId":"q",
        "agentId":"test","request":{"questions":questions,"wait":{"callId":"c"}}}),
    ));
    assert!(stage.shows(&format!("text {shown}")), "the choice");
    stage.click("choice-0");
    stage.click("submit-answer");
    let sent = requests(&jobs);
    let answer = &sent.last().unwrap().1["outcome"]["value"]["answers"][0];
    assert_eq!(answer["selected"], json!([odd]), "{sent:?}");

    let (mut stage, _jobs) = Stage::alone();
    open_plugins(&mut stage);
    stage.click("add-bundle");
    let about = format!("about {odd}");
    let found = json!({"status":"accepted","kind":"tarball","bundle":{},"name":odd,
        "version":odd,"host":odd,"description":about});
    plugins(&mut stage, ("x.tgz", "pluginManager/inspect", found));
    for text in [
        shown.to_owned(),
        format!("v{shown}"),
        format!("下载自 {shown}"),
        format!("about {shown}"),
    ] {
        assert!(stage.shows(&format!("text {text}")), "{text}");
    }
    let script = format!("script {odd}");
    let blocked = json!({"application":"failed","stage":"install","target":"x.tgz",
        "packageResult":{"kind":"build-blocked"},"pendingBuilds":[script]});
    plugins(
        &mut stage,
        ("x.tgz", "pluginManager/installBundle", blocked),
    );
    assert!(stage.shows(&format!("text script {shown}")));
    // To enable a plugin is to let it run. It chooses its title by itself.
    let list = json!([{"name":"odd","source":odd,"installed":true,"meta":{"title":{"zh":odd}}}]);
    stage.tell(Update::Response("pluginManager/listBundles", 0, Ok(list)));
    stage.click("switch-odd");
    let asked = format!("启用 {shown}？插件在本机以你的权限运行，并写入共享配置。");
    for text in [asked, format!("包名 odd · 来源 {shown}")] {
        assert!(stage.shows(&format!("text {text}")), "{text}");
    }
    // It is gone from the list.
    let list = json!([{"name":odd,"installed":true}]);
    stage.tell(Update::Response("pluginManager/listBundles", 0, Ok(list)));
    stage.click(&format!("switch-{odd}"));
    stage.tell(Update::Response(
        "pluginManager/listBundles",
        0,
        Ok(json!([])),
    ));
    assert!(stage.shows(&format!("about 包名 {shown}")));
}

/// A question that the session waits for. The first choice is preselected.
fn question(event: &str, call: &str, text: &str) -> Update {
    Update::Interaction(
        json!({"type":"waterfall","event":"user-questions/request","eventId":event,
        "agentId":"test","request":{"questions":choices(text),"wait":{"callId":call,"timed":true}}}),
    )
}
fn choices(text: &str) -> Value {
    json!([{"id":"q","question":text,"options":[{"label":"yes (Recommended)"},{"label":"no"}]}])
}
/// Questions that a session went on without, by call.
fn continued(rows: &[(&str, &str)]) -> Value {
    let row = |(call, text): &(&str, &str)| json!({"state":"continued","callId":call,"questions":choices(text)});
    json!({"active":rows.iter().map(row).collect::<Vec<_>>()})
}
/// Text and state of the question on screen.
fn asked(stage: &mut Stage) -> Option<(String, bool)> {
    stage.act(|app, _, _| {
        let ask = &app.desk.asks[app.ask_index()?];
        Some((ask.question().text.clone(), ask.busy))
    })
}
fn answers(jobs: &Receiver<Job>) -> Vec<Value> {
    let sent = requests(jobs).into_iter();
    sent.filter(|(method, _)| matches!(*method, "$events/result" | "userQuestions/answer"))
        .map(|(_, args)| args)
        .collect()
}

/// What the session waits for comes first. The rest stays within reach.
#[test]
fn the_blocking_question_is_shown_before_older_ones() {
    let (mut stage, _jobs) = Stage::alone();
    stage.tell(question("e", "new", "blocking"));
    let older = json!({"userQuestions":continued(&[("old", "older")])});
    stage.tell(Update::Projections(0, 0, older));
    let shown = |stage: &mut Stage| asked(stage).unwrap().0;
    assert_eq!(shown(&mut stage), "blocking");
    stage.click("fold-ask");
    assert_eq!(shown(&mut stage), "older");
    stage.click("fold-ask");
    assert!(!stage.shows("submit-answer"), "both are folded");
    stage.click("unfold-old");
    assert_eq!(shown(&mut stage), "older");
    stage.click("unfold-new");
    assert_eq!(shown(&mut stage), "blocking");
    // A card does not change while the user is at it.
    stage.click("unfold-old");
    stage.click("choice-1");
    stage.tell(question("f", "newest", "also blocking"));
    assert_eq!(shown(&mut stage), "older");
    stage.click("fold-ask");
    assert_eq!(shown(&mut stage), "also blocking");
}

/// Enter that was meant for one question does not answer the next.
#[test]
fn the_next_question_has_to_be_selected_again() {
    let (mut stage, jobs) = Stage::alone();
    stage.tell(question("a", "1", "first"));
    stage.tell(question("b", "2", "second"));
    let first = asked(&mut stage).unwrap().0;
    stage.click("answer-text");
    stage.key("enter");
    let sent = answers(&jobs);
    assert_eq!(sent.len(), 1);
    let event = sent[0]["eventId"].as_str().unwrap().to_owned();
    stage.tell(Update::Answered("window".into(), event, Ok(Value::Null)));
    assert_ne!(asked(&mut stage).unwrap().0, first);
    stage.key("enter");
    assert!(answers(&jobs).is_empty(), "it was answered unseen");
    stage.click("answer-text");
    stage.key("enter");
    assert_eq!(answers(&jobs).len(), 1);
}

/// A key that stays down is repeated. The first Enter was for what the user
/// saw, and the others are for nothing, whatever has taken its place. X11 does
/// not mark them, it only leaves out the release.
#[test]
fn enter_counts_once_while_it_is_held() {
    for marked in [true, false] {
        let alone = || {
            let (mut stage, jobs) = Stage::alone();
            stage.act(|app, _, _| app.aim.marked = marked);
            (stage, jobs)
        };
        let hold = |stage: &mut Stage| {
            for _ in 0..3 {
                // By then, all of it is ready and on screen.
                stage.act(|_, _, _| ());
                stage.draw();
                stage.key_down("enter", marked);
            }
        };
        // The next one comes with a choice.
        let (mut stage, jobs) = alone();
        let steps = ["one", "two"].map(|id| {
            let mut step = choices(id)[0].clone();
            step["id"] = json!(id);
            step
        });
        stage.tell(Update::Interaction(
            json!({"type":"waterfall","event":"user-questions/request","eventId":"e",
            "agentId":"test","request":{"questions":steps}}),
        ));
        stage.click("answer-text");
        stage.key_down("enter", false);
        hold(&mut stage);
        assert_eq!(asked(&mut stage), Some(("two".into(), false)));
        assert!(answers(&jobs).is_empty(), "it was answered unseen");
        stage.key_up("enter");
        stage.key("enter");
        assert_eq!(answers(&jobs).len(), 1);
        // A command that reads more is only completed.
        let (mut stage, jobs) = alone();
        commands(&mut stage);
        skills(&mut stage, json!([]));
        focus(&mut stage);
        stage.write("/no");
        stage.draw();
        stage.key_down("enter", false);
        hold(&mut stage);
        assert!(executed(&jobs).is_empty());
        assert_eq!(composed(&mut stage).0, "/note ");
        stage.key_up("enter");
        stage.key("enter");
        assert_eq!(executed(&jobs).len(), 1);
        // Nothing had the focus when it was pressed. Now a menu is open.
        let (mut stage, jobs) = alone();
        commands(&mut stage);
        skills(&mut stage, json!([]));
        stage.key_down("enter", false);
        focus(&mut stage);
        stage.act(|app, w, cx| {
            app.composer
                .update(cx, |input, cx| input.insert("/co", w, cx))
        });
        assert!(stage.shows("slash-compact"));
        hold(&mut stage);
        assert_eq!(composed(&mut stage).0, "/co");
        stage.key_up("enter");
        // Shift is released before Enter.
        stage.key("escape");
        stage.key_down("shift-enter", false);
        hold(&mut stage);
        assert!(executed(&jobs).is_empty());
        // The content of a request was not there when Enter was pressed.
        let (mut stage, jobs) = alone();
        guarded(&mut stage, "a", "bash", json!({"command":"ls"}));
        stage.click("approval");
        stage.slow();
        stage.poke(|app, _, _| app.desk.request = None);
        stage.key_down("enter", false);
        hold(&mut stage);
        assert!(!stage.shows("laying-out"));
        assert!(requests(&jobs).is_empty());
        stage.key_up("enter");
        stage.key("enter");
        assert_eq!(requests(&jobs).len(), 1);
        // A source is only checked once.
        let (mut stage, jobs) = alone();
        open_plugins(&mut stage);
        stage.click("add-bundle");
        stage.write("mine");
        requests(&jobs);
        stage.key_down("enter", false);
        assert_eq!(requests(&jobs).len(), 1);
        plugins(
            &mut stage,
            ("mine", "pluginManager/inspect", json!({"ok":false})),
        );
        hold(&mut stage);
        assert!(requests(&jobs).is_empty());
    }
}
/// On X11, only a release tells that Enter is pressed again. Nobody gets that
/// when nothing has the focus.
#[test]
fn a_lost_release_does_not_take_the_next_enter() {
    for way in ["click", "key", "time", "held"] {
        let (mut stage, jobs) = Stage::alone();
        stage.act(|app, _, _| app.aim.marked = false);
        stage.tell(question("e", "c", "?"));
        stage.click("answer-text");
        stage.key_down("enter", false);
        assert_eq!(answers(&jobs).len(), 1);
        stage.tell(taken("e"));
        compose(&mut stage, "typed");
        focus(&mut stage);
        match way {
            "click" => {
                let mut composer = stage.place("send").center();
                composer.y -= gpui::px(40.);
                stage.click_at(composer);
            }
            "key" => stage.write("x"),
            "time" => stage.act(|app, _, _| {
                let down = app.aim.down.as_mut().unwrap();
                *down = down.checked_sub(Duration::from_secs(3)).unwrap();
            }),
            _ => (),
        }
        stage.key("enter");
        let sent = jobs.try_iter().any(|job| matches!(job, Job::Prompt(..)));
        assert_eq!(sent, way != "held", "{way}");
    }
}

/// Calls are only unique within a session.
#[test]
fn questions_of_two_sessions_stay_apart() {
    let (mut stage, _jobs) = Stage::alone();
    stage.tell(question("e", "call", "?"));
    stage.click("choice-1");
    let row = continued(&[("call", "?")]);
    stage.act(|app, w, cx| {
        app.session = "other".into();
        app.continued_questions(0, &row, w, cx);
    });
    let count = |stage: &mut Stage| stage.act(|app, _, _| app.desk.asks.len());
    assert_eq!(count(&mut stage), 2);
    let selected = stage.act(|app, _, _| app.desk.asks[1].draft().selected.clone());
    assert_eq!(selected, [0], "it took over the draft");
    // Now both sessions went on.
    stage.act(|app, w, cx| {
        app.session = "test".into();
        app.continued_questions(0, &row, w, cx);
    });
    assert_eq!(count(&mut stage), 2);
    assert!(stage.act(|app, _, _| app.desk.asks.iter().all(|ask| ask.event.is_none())));
}

/// An answer that did not arrive is still there, and can be sent again as it is
/// or changed.
#[test]
fn an_answer_that_did_not_arrive_is_not_lost() {
    for (more, count) in [("", 1), (" more", 1), ("", 2), (" more", 2)] {
        let (mut stage, jobs) = Stage::alone();
        let first = json!({"id":"p","question":"first","options":[{"label":"yes"},{"label":"no"}]});
        let last = json!({"id":"q","question":"last"});
        let questions = &[first, last][2 - count..];
        stage.tell(Update::Interaction(
            json!({"type":"waterfall","event":"user-questions/request","eventId":"e",
            "agentId":"test","request":{"questions":questions,"wait":{"callId":"c"}}}),
        ));
        let sent = || {
            let sent = requests(&jobs).into_iter();
            let sent = sent.filter(|(method, _)| *method == "$events/result");
            sent.map(|(_, args)| args).collect::<Vec<_>>()
        };
        let answer = |text: &str| {
            let chosen = json!({"id":"p","selected":["no"]});
            let typed = json!({"id":"q","selected":[],"custom":text});
            let answers = &[chosen, typed][2 - count..];
            json!({"clientId":"window","eventId":"e",
                "outcome":{"kind":"result","value":{"answers":answers}}})
        };
        if count == 2 {
            stage.click("choice-1");
        }
        stage.click("answer-text");
        stage.write("typed");
        stage.click("submit-answer");
        assert_eq!(sent(), [answer("typed")]);
        // Nothing changes as long as it is on its way.
        stage.write("x");
        stage.click("submit-answer");
        stage.click("skip-question");
        assert!(sent().is_empty());
        let lost = Err(anyhow::anyhow!("timeout"));
        stage.tell(Update::Answered("window".into(), "e".into(), lost));
        let reason = |stage: &mut Stage| stage.act(|app, _, _| app.desk.asks[0].error.clone());
        assert_eq!(reason(&mut stage), "回答未送达，请重试 · timeout");
        assert!(sent().is_empty(), "nobody sent it again");
        if count == 2 {
            stage.click("previous-question");
            stage.click("next-question");
        }
        if !more.is_empty() {
            stage.click("answer-text");
            stage.write(more);
            assert_eq!(reason(&mut stage), "");
        }
        stage.click("submit-answer");
        assert_eq!(sent(), [answer(&format!("typed{more}"))]);
        stage.tell(taken("e"));
        assert!(!stage.shows("answer-text"));
        assert_eq!(composed(&mut stage).0, "");
    }
}

/// The reply to a late answer belongs to the question that was answered.
#[test]
fn late_answers_are_told_apart() {
    for failed in [false, true] {
        let (mut stage, jobs) = Stage::alone();
        let rows = continued(&[("1", "first"), ("2", "second")]);
        stage.tell(Update::Projections(0, 0, json!({"userQuestions":rows})));
        // The newest comes first.
        let mut ids = Vec::new();
        for _ in 0..2 {
            stage.click("submit-answer");
            ids.extend(jobs.try_iter().filter_map(|job| match job {
                Job::Long(id, "userQuestions/answer", ..) => Some(id),
                _ => None,
            }));
            stage.click("fold-ask");
        }
        let reply = if failed {
            Err(anyhow::anyhow!("timeout"))
        } else {
            Ok(json!(true))
        };
        stage.tell(Update::Long(ids[0].clone(), "userQuestions/answer", reply));
        let left = stage.act(|app, _, _| {
            let asks = app.desk.asks.iter();
            asks.map(|ask| (ask.call.clone(), ask.busy))
                .collect::<Vec<_>>()
        });
        assert_eq!(left, [("1".to_owned(), true), ("2".into(), false)]);
        let shown = ["unfold-1", "unfold-2"].map(|line| stage.shows(line));
        assert_eq!(shown, [true, failed]);
    }
}

/// What the Harness tells about the question `c`, and about its late answer.
fn late(stage: &mut Stage, (seq, what): (u64, &str)) {
    let [reply, other] =
        ["user-question-reply", "tool"].map(|kind| json!({"source":{"kind":kind,"callId":"c"}}));
    let answer = json!({"callId":"c","answers":[{"id":"q","selected":[],"custom":what}]});
    let state = match what {
        "turn ends" => return next_at(stage, seq, ("turn/end", json!({"turn":90}))),
        "waits" => json!({"inbox":{"next-step":[reply],"next-turn":[]}}),
        // Something else about that call can wait there as well.
        "claimed" => json!({"inbox":{"next-step":[],"next-turn":[other]}}),
        "listed" => json!({"userQuestions":listed(choices("?"), 0)}),
        "asked again" => {
            let row = json!({"callId":"c","state":"open","questions":choices("?")});
            json!({"userQuestions":{"active":[row]}})
        }
        _ => json!({"userQuestions":{"active":[],"settled":[answer]}}),
    };
    let epoch = stage.act(|app, _, _| app.epoch);
    stage.tell(Update::Projections(epoch, seq, state));
}
/// A late question with an answer that is not sent yet.
fn typed_late() -> (Stage, Receiver<Job>) {
    let (mut stage, jobs) = Stage::alone();
    late(&mut stage, (1, "listed"));
    stage.click("answer-text");
    stage.write("typed");
    (stage, jobs)
}
/// Send it. This is the reply of the Harness, when that took it.
fn submit_late(stage: &mut Stage, jobs: &Receiver<Job>) -> Update {
    stage.click("submit-answer");
    let id = jobs.try_iter().find_map(|job| match job {
        Job::Long(id, "userQuestions/answer", ..) => Some(id),
        _ => None,
    });
    Update::Long(id.unwrap(), "userQuestions/answer", Ok(json!(true)))
}

/// A late answer waits in the inbox until a step begins with it. For as long,
/// the question is listed as before. When the turn ends without such a step,
/// it is open again. All of that comes in some order.
#[test]
fn a_late_answer_waits_until_it_is_read() {
    let [waits, claimed, ends] = [(2, "waits"), (4, "claimed"), (9, "turn ends")];
    let listed = [3, 5].map(|seq| (seq, "listed"));
    let read = [waits, listed[0], claimed, listed[1], (6, "typed"), ends];
    for steps in [
        &read[..],
        &[waits, claimed, ends],
        &[waits, ends, claimed],
        &[ends, waits, claimed],
        // The inbox changes again before that.
        &[waits, claimed, (12, "claimed"), ends],
        // It waits for the next turn.
        &[
            waits,
            claimed,
            (5, "waits"),
            ends,
            (12, "claimed"),
            (14, "turn ends"),
        ],
    ] {
        for place in 0..=steps.len() {
            let (mut stage, jobs) = typed_late();
            let mut taken = Some(submit_late(&mut stage, &jobs));
            for i in 0..=steps.len() {
                if i == place {
                    stage.tell(taken.take().unwrap());
                }
                let Some(step) = steps.get(i) else { break };
                late(&mut stage, *step);
                let sent = taken.is_none() || steps[..=i].contains(&waits);
                if sent && i + 1 < steps.len() {
                    assert_eq!(asked(&mut stage), None, "{steps:?} {place} {i}");
                }
            }
            if steps == read {
                let left = (asked(&mut stage), composed(&mut stage).0);
                assert_eq!(left, (None, String::new()));
                continue;
            }
            let shown = |stage: &mut Stage| {
                let text = stage.act(|app, _, cx| app.ask_input.read(cx).value());
                (asked(stage), text.to_string())
            };
            let open = (Some(("?".into(), false)), "typed".into());
            assert_eq!(shown(&mut stage), open, "{steps:?} {place}");
            let taken = submit_late(&mut stage, &jobs);
            stage.tell(taken);
            let none = (None, String::new());
            assert_eq!(shown(&mut stage), none, "{steps:?} {place}");
        }
    }
}
/// The same with another session on screen in between, or no connection, and
/// with an answer that another client gave.
#[test]
fn a_late_answer_waits_in_its_own_session() {
    let open = Some(("?".to_owned(), false));
    let [waits, claimed, ends] = [(2, "waits"), (4, "claimed"), (9, "turn ends")];
    for (offline, early) in [(true, true), (false, true), (false, false)] {
        let (mut stage, jobs) = typed_late();
        let mut taken = Some(submit_late(&mut stage, &jobs));
        if early {
            late(&mut stage, waits);
            stage.tell(taken.take().unwrap());
        }
        if offline {
            reconnect(&mut stage);
        } else {
            // That one has a question with the same id.
            enter(&mut stage, "other");
            late(&mut stage, (1, "listed"));
            if let Some(taken) = taken {
                stage.tell(taken);
            }
            assert_eq!(asked(&mut stage), open);
            late(&mut stage, ends);
            stage.act(|app, w, cx| app.select("test".into(), w, cx));
        }
        // Nothing is known about it before the list.
        assert_eq!(asked(&mut stage), None);
        for step in [waits, (3, "listed"), claimed] {
            late(&mut stage, step);
            assert_eq!(asked(&mut stage), None);
        }
        late(&mut stage, ends);
        assert_eq!(asked(&mut stage), open);
        let text = stage.act(|app, _, cx| app.ask_input.read(cx).value());
        assert_eq!(text, "typed");
    }
    let (mut stage, _jobs) = typed_late();
    for step in [waits, claimed] {
        late(&mut stage, step);
        assert_eq!(asked(&mut stage), None);
    }
    late(&mut stage, (6, "other"));
    let left = (asked(&mut stage), composed(&mut stage).0);
    assert_eq!(left, (None, TYPED.to_owned()));
    // The next question with that id can come within the same turn.
    late(&mut stage, (7, "listed"));
    assert_eq!(asked(&mut stage), open);
    // While the first answer still waits, it counts for the next one.
    let (mut stage, _jobs) = typed_late();
    for step in [waits, (3, "asked again"), (5, "listed")] {
        late(&mut stage, step);
        assert_eq!(asked(&mut stage), None);
    }
    stage.tell(question("e", "c", "!"));
    assert_eq!(asked(&mut stage), Some(("!".into(), false)));
}

/// A question can end without the answer that the user is writing: another
/// client was faster, or the plugin is gone. The text goes to the composer.
#[test]
fn text_for_a_question_that_ended_is_kept() {
    let typed = |stage: &mut Stage| {
        stage.click("answer-text");
        stage.write("typed");
    };
    let left = |stage: &mut Stage| {
        stage.act(|app, _, cx| {
            let text = app.composer.read(cx).value().to_string();
            (app.desk.asks.len() + app.desk.lost.len(), text)
        })
    };
    let kept = || (0, "?\ntyped".to_owned());
    let active = |rows: Value| Update::Projections(0, 9, json!({"userQuestions":rows}));
    let gone = || active(Value::Null);
    let mut stage = Stage::alone().0;
    stage.tell(active(continued(&[("call", "?")])));
    typed(&mut stage);
    stage.tell(gone());
    assert_eq!(left(&mut stage), kept());
    // This answer is on its way, and its reply tells what became of it.
    for (reply, expected) in [
        (Ok(json!(true)), (0, String::new())),
        (Ok(json!(false)), kept()),
        (Err(anyhow::anyhow!("closed")), kept()),
    ] {
        let (mut stage, jobs) = Stage::alone();
        stage.tell(active(continued(&[("call", "?")])));
        typed(&mut stage);
        stage.click("submit-answer");
        let id = jobs.try_iter().find_map(|job| match job {
            Job::Long(id, "userQuestions/answer", ..) => Some(id),
            _ => None,
        });
        stage.tell(gone());
        stage.tell(Update::Long(id.unwrap(), "userQuestions/answer", reply));
        assert_eq!(left(&mut stage), expected);
    }
    // The Harness tells everyone but the client whose answer it took. Its
    // reply to an answer that is too late looks the same, and comes in any
    // order.
    let cancel = || Update::Interaction(json!({"type":"cancel","eventId":"e"}));
    let reply = || Update::Answered("window".into(), "e".into(), Ok(Value::Null));
    let waiting = json!({"active":[{"state":"open","callId":"call","questions":choices("?")}]});
    for listed in [false, true] {
        for (news, expected) in [
            (vec![reply()], (0, String::new())),
            (vec![cancel(), reply()], kept()),
            (vec![reply(), cancel()], kept()),
        ] {
            let (mut stage, _jobs) = Stage::alone();
            if listed {
                stage.tell(active(waiting.clone()));
            }
            stage.tell(question("e", "call", "?"));
            typed(&mut stage);
            stage.click("submit-answer");
            news.into_iter().for_each(|news| stage.tell(news));
            if listed {
                stage.tell(gone());
            }
            assert_eq!(left(&mut stage), expected);
        }
    }
    // The clock of another client can end the wait as well. Then the session
    // goes on, and the question comes back with everything that was chosen. An
    // answer can be on its way then, and the session can be closed or opening.
    let went_on = || active(continued(&[("call", "?")]));
    for (order, answered, lasts) in (0..20).map(|i| (i / 4, i % 2 == 1, i % 4 > 1)) {
        let (mut stage, _jobs) = Stage::alone();
        stage.tell(active(waiting.clone()));
        stage.tell(question("e", "call", "?"));
        typed(&mut stage);
        if answered {
            stage.click("submit-answer");
            stage.tell(reply());
        }
        let order = [
            ["cancel", "list"].as_slice(),
            &["list", "cancel"],
            &["open", "cancel", "read"],
            &["open", "read", "cancel"],
            &["cancel", "open", "read"],
        ][order];
        if order.contains(&"open") {
            enter(&mut stage, "other");
        }
        for news in order {
            let rows = match lasts {
                true => continued(&[("call", "?")]),
                false => Value::Null,
            };
            match *news {
                "cancel" => stage.tell(cancel()),
                "list" => stage.tell(active(rows)),
                "open" => stage.act(|app, w, cx| app.select("test".into(), w, cx)),
                _ => {
                    let epoch = stage.act(|app, _, _| app.epoch);
                    let state = json!({"asOf":9,"userQuestions":rows});
                    stage.tell(Update::Snapshot(epoch, Default::default(), state));
                }
            }
        }
        let case = format!("{order:?} {answered} {lasts}");
        if lasts {
            assert_eq!(left(&mut stage), (1, String::new()), "{case}");
            let draft = |app: &Desktop| app.desk.asks[0].draft().custom.clone();
            assert_eq!(stage.act(|app, _, _| draft(app)), "typed", "{case}");
        } else {
            assert_eq!(left(&mut stage), kept(), "{case}");
        }
    }
    let (mut stage, _jobs) = Stage::alone();
    stage.tell(active(waiting.clone()));
    stage.tell(question("e", "call", "?"));
    stage.click("choice-1");
    stage.tell(cancel());
    stage.tell(went_on());
    let chosen = stage.act(|app, _, _| app.desk.asks[0].draft().selected.clone());
    assert_eq!(chosen, [1], "the recommended choice took its place");
    // What happened while the connection was lost is known from the list.
    for (rows, expected) in [
        (Value::Null, kept()),
        (waiting, (1, String::new())),
        (continued(&[("call", "?")]), (1, String::new())),
    ] {
        let (mut stage, _jobs) = Stage::alone();
        stage.tell(Update::Interaction(
            json!({"type":"waterfall","event":"user-questions/request","eventId":"e",
            "agentId":"test","request":{"questions":choices("?"),"timeout":{"id":"t"},
                "wait":{"callId":"call","timed":false}}}),
        ));
        typed(&mut stage);
        stage.act(|app, _, cx| {
            let jobs = app.jobs.take();
            app.offline("测试".into(), cx);
            (app.jobs, app.client) = (jobs, "window".into());
        });
        let went_on = rows["active"][0]["state"] == "continued";
        stage.tell(active(rows));
        assert_eq!(left(&mut stage), expected);
        if went_on {
            let draft = |app: &Desktop| app.desk.asks[0].draft().custom.clone();
            assert_eq!(stage.act(|app, _, _| draft(app)), "typed");
        }
    }
}

/// The id of a call can come again, and two can ask the same. Text stays with
/// the question that it was written for, also when its end is told last.
#[test]
fn text_is_not_given_to_another_question() {
    for (other, answered) in [("c", false), ("c", true), ("d", false), ("d", true)] {
        let (mut stage, _jobs) = Stage::alone();
        stage.tell(question("e", "c", "?"));
        stage.click("answer-text");
        stage.write("typed");
        if answered {
            stage.click("submit-answer");
            stage.tell(taken("e"));
        }
        let list = |seq, rows: Value| Update::Projections(0, seq, json!({"userQuestions":rows}));
        let text = if other == "c" { "next" } else { "?" };
        stage.tell(list(1, continued(&[(other, text)])));
        let given = stage.act(|app, _, _| {
            let mut asks = app.desk.asks.iter();
            let other = asks.find(|ask| ask.event.is_none()).unwrap();
            other.draft().custom.clone()
        });
        assert_eq!(given, "", "{other} {answered}");
        let over = json!({"type":"cancel","eventId":"e"});
        stage.tell(Update::Interaction(over));
        stage.tell(list(2, Value::Null));
        assert_eq!(composed(&mut stage).0, "?\ntyped", "{other} {answered}");
    }
}

/// The user can answer the next question before the Harness tells that the
/// answer to the last one came too late.
#[test]
fn each_answer_can_be_too_late() {
    for order in [["a", "b"], ["b", "a"]] {
        let (mut stage, _jobs) = Stage::alone();
        for event in ["a", "b"] {
            stage.tell(question(event, event, event));
            stage.click("answer-text");
            stage.write("typed");
            stage.click("submit-answer");
            let taken = Update::Answered("window".into(), event.into(), Ok(Value::Null));
            stage.tell(taken);
        }
        assert_eq!(composed(&mut stage), Default::default());
        for event in [order, order].concat() {
            let ended = json!({"type":"cancel","eventId":event});
            stage.tell(Update::Interaction(ended));
        }
        assert_eq!(composed(&mut stage).0, format!("{}\ntyped", order[0]));
        compose(&mut stage, "");
        stage.click("switch-draft");
        assert_eq!(composed(&mut stage).0, format!("{}\ntyped", order[1]));
        assert!(!stage.shows("switch-draft"), "each one is kept once");
    }
}

/// The news that an answer came too late can itself come late. Only many
/// other answers push out what was typed. Those that the clock sent do not.
#[test]
fn an_answer_is_kept_however_late_the_news() {
    for (others, left) in [(31, "first\ntyped"), (32, "")] {
        let (mut stage, jobs) = Stage::alone();
        let mut asks = |event: &str, used: bool| {
            stage.tell(question(event, event, event));
            if event == "first" {
                stage.click("answer-text");
                stage.write("typed");
            }
            if used {
                stage.click("submit-answer");
            } else {
                let over = json!({"remainingMs":0});
                stage.tell(Update::Watched(format!("ask:{event}"), Some(over)));
                stage.cx.advance_clock(Duration::from_millis(500));
                stage.cx.run_until_parked();
            }
            let sent = answers(&jobs).remove(0);
            assert_eq!(sent["outcome"]["kind"] == "result", used);
            stage.tell(taken(event));
        };
        asks("first", true);
        for i in 0..32 {
            asks(&format!("late-{i}"), false);
        }
        for i in 0..others {
            asks(&i.to_string(), true);
        }
        let over = json!({"type":"cancel","eventId":"first"});
        stage.tell(Update::Interaction(over));
        assert_eq!(composed(&mut stage).0, left, "{others}");
    }
}

/// An answer can be started before the Harness says how long it waits.
#[test]
fn an_early_start_stops_the_clock() {
    let (mut stage, jobs) = Stage::alone();
    stage.tell(question("e", "call", "?"));
    stage.click("choice-1");
    let frame = || Some(json!({"remainingMs":300}));
    stage.tell(Update::Watched("ask:e".into(), frame()));
    let waits = |stage: &mut Stage| stage.act(|app, _, _| app.desk.asks[0].wait.clone());
    assert_eq!(waits(&mut stage), Wait::Held);
    // A new connection asks again. The user is still at it.
    stage.act(|app, _, cx| {
        let jobs = app.jobs.take();
        app.offline("测试".into(), cx);
        (app.jobs, app.client) = (jobs, "window".into());
    });
    stage.tell(question("e", "call", "?"));
    stage.tell(Update::Watched("ask:e".into(), frame()));
    assert_eq!(waits(&mut stage), Wait::Held);
    // The Harness has to be told about a deadline of its own.
    requests(&jobs);
    let (mut stage, jobs) = Stage::alone();
    stage.tell(Update::Interaction(
        json!({"type":"waterfall","event":"user-questions/request","eventId":"e",
        "agentId":"test","request":{"questions":choices("?"),"timeout":{"id":"t"}}}),
    ));
    stage.click("choice-1");
    assert!(requests(&jobs).is_empty(), "there is no deadline yet");
    stage.tell(Update::Watched("ask:e".into(), frame()));
    assert_eq!(requests(&jobs)[0].0, "userQuestions/holdTimeout");
}

/// Two calls can ask the same. A draft returns to the one it was written for.
#[test]
fn a_draft_returns_to_its_own_question() {
    let (mut stage, jobs) = Stage::alone();
    stage.tell(question("e", "answered", "?"));
    stage.click("choice-1");
    stage.act(|app, _, cx| {
        let jobs = app.jobs.take();
        app.offline("测试".into(), cx);
        (app.jobs, app.client) = (jobs, "window".into());
    });
    stage.tell(question("f", "other", "?"));
    stage.tell(question("e", "answered", "?"));
    let drafts = stage.act(|app, _, _| {
        let asks = app.desk.asks.iter();
        asks.map(|ask| (ask.call.clone(), ask.draft().selected.clone(), ask.engaged))
            .collect::<Vec<_>>()
    });
    assert_eq!(
        drafts,
        [
            ("other".into(), vec![0], false),
            ("answered".into(), vec![1], true)
        ]
    );
    drop(jobs);
}

/// What a session went on without, after some answers to the same call.
fn listed(questions: Value, answered: usize) -> Value {
    let row = json!({"state":"continued","callId":"c","questions":questions});
    let answer = json!({"callId":"c","answers":[{"id":"q","selected":["no"]}]});
    json!({"active":[row],"settled":vec![answer; answered]})
}
/// A later call can have the id of an earlier one. What was written for that is
/// no answer to the next question, however much they look alike.
#[test]
fn a_draft_is_not_given_to_the_next_question_of_a_call() {
    let mut another_choice = choices("?");
    another_choice[0]["options"][1]["label"] = json!("later");
    for (i, (questions, answered)) in [
        (choices("?"), 0),
        (choices("!"), 0),
        (another_choice, 0),
        (choices("?"), 1),
    ]
    .into_iter()
    .enumerate()
    {
        for way in ["at once", "away", "offline"] {
            let (mut stage, jobs) = Stage::alone();
            let list = json!({"userQuestions":listed(choices("?"), 0)});
            stage.tell(Update::Projections(0, 1, list));
            stage.click("answer-text");
            stage.write("typed");
            match way {
                "away" => enter(&mut stage, "other"),
                "offline" => reconnect(&mut stage),
                _ => (),
            }
            let list = json!({"asOf":32,"userQuestions":listed(questions.clone(), answered)});
            let update = if way == "at once" {
                Update::Projections(0, 32, list)
            } else {
                let epoch = stage.act(|app, w, cx| {
                    app.select("test".into(), w, cx);
                    app.epoch
                });
                Update::Snapshot(epoch, Default::default(), list)
            };
            stage.tell(update);
            let text = questions[0]["question"].as_str().unwrap();
            assert_eq!(asked(&mut stage).unwrap().0, text);
            answers(&jobs);
            stage.click("submit-answer");
            let sent = answers(&jobs).remove(0)["answer"]["answers"][0].clone();
            let (answer, left) = match i {
                0 => (json!({"id":"q","selected":[],"custom":"typed"}), ""),
                _ => (json!({"id":"q","selected":["yes"]}), TYPED),
            };
            assert_eq!(
                (sent, &*composed(&mut stage).0),
                (answer, left),
                "{i} {way}"
            );
        }
    }
}
/// A question that is still open has the same number in each connection. With
/// another one, the call asks once more, and the first question is over.
#[test]
fn a_draft_is_not_given_to_the_next_request_of_a_call() {
    for (number, typed, kept) in [("first", "typed", ""), ("second", "", TYPED)] {
        for offline in [true, false] {
            let (mut stage, _jobs) = Stage::alone();
            let open = json!({"active":[{"callId":"c","state":"open","questions":choices("?")}]});
            let open = json!({"userQuestions":open});
            stage.tell(Update::Projections(0, 1, open));
            stage.tell(placed(question("first", "c", "?"), 1));
            stage.click("answer-text");
            stage.write("typed");
            if offline {
                reconnect(&mut stage);
            } else {
                let end = json!({"type":"cancel","eventId":"first"});
                stage.tell(Update::Interaction(end));
            }
            stage.tell(placed(question(number, "c", "?"), 5));
            let text = stage.act(|app, _, _| {
                let all: Vec<_> = app.desk.asks.iter().map(|ask| ask.draft()).collect();
                assert_eq!(all.len(), 1);
                all[0].custom.clone()
            });
            assert_eq!((&*text, &*composed(&mut stage).0), (typed, kept));
        }
    }
}
/// Two texts can be kept for one call. The first was sent, and nothing told yet
/// whether it counts. The card of the second question gets its own one.
#[test]
fn the_last_draft_of_a_call_returns() {
    let (mut stage, _jobs) = Stage::alone();
    for (event, text) in [("first", "sent"), ("second", "typed")] {
        stage.tell(question(event, "c", "?"));
        stage.click("answer-text");
        stage.write(text);
        if event == "first" {
            stage.click("submit-answer");
            stage.tell(taken(event));
        }
    }
    reconnect(&mut stage);
    let epoch = stage.act(|app, _, _| app.epoch);
    let list = json!({"userQuestions":listed(choices("?"), 0)});
    stage.tell(Update::Projections(epoch, 1, list));
    let drafts = stage.act(|app, _, _| {
        let asks = app.desk.asks.iter();
        asks.map(|ask| ask.draft().custom.clone())
            .collect::<Vec<_>>()
    });
    assert_eq!(drafts, ["typed"]);
}
/// A list can be older than a question. What it says is about an earlier one
/// with that id, which the session went on without.
#[test]
fn an_older_list_does_not_end_a_question() {
    let (mut stage, _jobs) = Stage::alone();
    let list = json!({"userQuestions":listed(choices("?"), 0)});
    stage.tell(Update::Projections(0, 2, list.clone()));
    stage.tell(placed(question("e", "c", "?"), 5));
    stage.click("answer-text");
    stage.write("typed");
    stage.tell(Update::Projections(0, 4, list));
    let waits = |stage: &mut Stage| {
        stage.act(|app, _, _| {
            let asks = app.desk.asks.iter();
            asks.map(|ask| (ask.event.is_some(), ask.draft().custom.clone()))
                .collect::<Vec<_>>()
        })
    };
    let (first, second) = ((false, String::new()), (true, "typed".to_owned()));
    assert_eq!(waits(&mut stage), [first, second.clone()]);
    let open = json!({"active":[{"callId":"c","state":"open","questions":choices("?")}]});
    stage.tell(Update::Projections(0, 5, json!({"userQuestions":open})));
    assert_eq!(waits(&mut stage), [second]);
}
/// The plugin of a question can be gone, which leaves no answer. When the same
/// is asked once more, the session waits again, and the old card is over.
#[test]
fn a_question_that_is_asked_again_takes_the_place_of_the_old_card() {
    let (mut stage, _jobs) = Stage::alone();
    let list = json!({"userQuestions":listed(choices("?"), 0)});
    stage.tell(Update::Projections(0, 1, list));
    stage.click("answer-text");
    stage.write("typed");
    let open = json!({"active":[{"callId":"c","state":"open","questions":choices("?")}]});
    stage.tell(Update::Projections(0, 2, json!({"userQuestions":open})));
    assert_eq!(asked(&mut stage), None);
    assert_eq!(composed(&mut stage).0, TYPED);
}
/// The session went on, and somebody has answered the call in between. Nobody
/// knows whether that was this question, or which one is listed now.
#[test]
fn text_for_a_question_that_nobody_lists_is_kept() {
    for (answered, order) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
        let (mut stage, _jobs) = Stage::alone();
        let open = json!({"active":[{"callId":"c","state":"open","questions":choices("?")}]});
        stage.tell(Update::Projections(0, 1, json!({"userQuestions":open})));
        stage.tell(placed(question("e", "c", "?"), 1));
        stage.click("answer-text");
        stage.write("typed");
        let list = json!({"userQuestions":listed(choices("?"), answered)});
        let mut news = [
            Update::Projections(0, 2, list),
            Update::Interaction(json!({"type":"cancel","eventId":"e"})),
        ];
        news.rotate_left(order);
        news.into_iter().for_each(|news| stage.tell(news));
        let (count, typed) = stage.act(|app, _, _| {
            let ask = &app.desk.asks[0];
            (app.desk.asks.len(), ask.draft().custom.clone())
        });
        let kept = composed(&mut stage).0;
        let expected = if answered == 0 {
            ("typed", "")
        } else {
            ("", TYPED)
        };
        assert_eq!((count, (&*typed, &*kept)), (1, expected), "{order}");
    }
}
/// The answer to the earlier one can still be on its way. Its reply is not
/// about the next one.
#[test]
fn a_reply_is_not_given_to_the_next_question_of_a_call() {
    for (taken, text, answered, again) in [
        (true, "!", 0, false),
        (false, "!", 0, false),
        (true, "?", 1, false),
        (false, "?", 1, false),
        (true, "?", 0, true),
        (false, "?", 0, true),
    ] {
        let (mut stage, jobs) = Stage::alone();
        let list = json!({"userQuestions":listed(choices("?"), 0)});
        stage.tell(Update::Projections(0, 1, list));
        stage.click("answer-text");
        stage.write("typed");
        stage.click("submit-answer");
        let id = jobs.try_iter().find_map(|job| match job {
            Job::Long(id, "userQuestions/answer", ..) => Some(id),
            _ => None,
        });
        // Another question can change the list as well. In between, the call
        // waits for an answer again.
        for (seq, text, answered) in [(2, "?", 0), (3, "?", 0), (4, text, answered)] {
            let mut list = json!({"userQuestions":listed(choices(text), answered)});
            if again && seq == 3 {
                list["userQuestions"]["active"][0]["state"] = json!("open");
            }
            stage.tell(Update::Projections(0, seq, list));
            assert_eq!(asked(&mut stage), Some(("?".into(), true)));
        }
        let reply = Ok(json!(taken));
        stage.tell(Update::Long(id.unwrap(), "userQuestions/answer", reply));
        assert_eq!(asked(&mut stage), Some((text.into(), false)));
        assert_eq!(composed(&mut stage).0, if taken { "" } else { TYPED });
    }
}

/// A question that no tool call asked. A list does not have it.
fn unlisted(event: &str, timeout: Option<&str>) -> Update {
    let timeout = timeout.map(|id| json!({"id":id}));
    Update::Interaction(
        json!({"type":"waterfall","event":"user-questions/request","eventId":event,
        "agentId":"test","request":{"questions":choices("?"),"timeout":timeout}}),
    )
}

/// A question that is still open comes back with the number that it had.
/// Another one can ask the same, and its answer may not be the same.
#[test]
fn a_draft_is_not_given_to_a_question_that_looks_the_same() {
    for timeout in [None, Some("t")] {
        for (next, left) in [("new", "onetwo"), ("one", "two"), ("two", "one")] {
            let (mut stage, _jobs) = Stage::alone();
            for (i, event) in ["one", "two"].into_iter().enumerate() {
                stage.tell(unlisted(event, timeout));
                stage.act(|app, _, _| {
                    app.desk.asks[i].engage();
                    app.desk.asks[i].write(event);
                });
            }
            reconnect(&mut stage);
            stage.tell(unlisted(next, timeout));
            let typed = if next == "new" { "" } else { next };
            let kept = stage.act(|app, _, _| {
                let ask = &app.desk.asks[0];
                assert_eq!(
                    (&*ask.draft().custom, ask.engaged),
                    (typed, !typed.is_empty())
                );
                let kept = [(); 2].map(|_| app.drafts.restore("test").text);
                kept.map(|text| text.replace("?\n", ""))
            });
            assert_eq!(kept.iter().rev().cloned().collect::<String>(), left);
        }
    }
}

/// Nothing tells whether such a question ended while the connection was lost.
/// So its text has to be within reach without it.
#[test]
fn text_for_an_unlisted_question_outlasts_the_connection() {
    for case in 0..12 {
        let [away, written] = [1, 2].map(|bit| case & bit > 0);
        let (sent, replied) = (case >= 4, case >= 8);
        let next = if written { "next" } else { "" };
        let (mut stage, _jobs) = Stage::alone();
        compose(&mut stage, next);
        stage.tell(unlisted("e", Some("t")));
        stage.click("answer-text");
        stage.write("typed");
        if sent {
            stage.click("submit-answer");
        }
        if replied {
            stage.tell(taken("e"));
        }
        if away {
            enter(&mut stage, "other");
        }
        // It can break off more than once.
        for _ in 0..2 {
            reconnect(&mut stage);
        }
        assert_eq!(stage.shows("switch-draft"), !away);
        enter(&mut stage, "test");
        let epoch = stage.act(|app, _, _| app.epoch);
        let none = json!({"userQuestions":null});
        stage.tell(Update::Projections(epoch, 10, none));
        assert_eq!(composed(&mut stage).0, next);
        let hint = hint(&mut stage);
        assert!(hint.contains("连接中断"), "{hint}");
        assert_eq!(hint.contains("未知"), sent, "{hint}");
        // One that was answered does not come back.
        let waits = stage.act(|app, _, _| app.desk.lost.len());
        assert_eq!(waits, usize::from(!replied));
        stage.click("switch-draft");
        assert_eq!(composed(&mut stage).0, "?\ntyped");
        assert_eq!(stage.shows("switch-draft"), written, "there is one copy");
    }
}

/// The reply to an answer, which does not tell whether it counts.
fn taken(event: &str) -> Update {
    Update::Answered("window".into(), event.into(), Ok(Value::Null))
}

/// After the connection broke off, nobody tells that an answer came too late.
/// The history can show that it did not, now or when it is read again.
#[test]
fn an_answer_that_may_be_late_outlasts_the_connection() {
    let answer = |text: &str| json!({"answers":[{"id":"q","selected":[],"custom":text}]});
    let [same, other] = ["typed", "other"].map(|text| answer(text).to_string());
    let read = |stage: &mut Stage, output: Option<&String>| {
        let message = json!({"toolCallId":"c","content":[{"type":"text","text":output}]});
        let event = json!({"seq":9,"type":"tool/result","data":{"message":message}});
        let records = output.map(|_| json!({"event":event}));
        let history = Timeline::snapshot(&json!({"records":Vec::from_iter(records)}));
        let epoch = stage.act(|app, _, _| app.epoch);
        let state = json!({"asOf":9,"userQuestions":null});
        stage.tell(Update::Snapshot(epoch, history, state));
    };
    for (before, after, kept) in [
        (None, None, true),
        (None, Some(&other), true),
        (None, Some(&same), false),
        (Some(&other), None, true),
        (Some(&same), None, false),
    ] {
        // The reply comes before the result, after it, or never.
        for (reply, away) in (0..6).map(|i| (["first", "last", "lost"][i / 2], i % 2 == 0)) {
            let (mut stage, _jobs) = Stage::alone();
            stage.tell(placed(question("e", "c", "?"), 8));
            stage.click("answer-text");
            stage.write("typed");
            stage.click("submit-answer");
            if reply == "first" {
                stage.tell(taken("e"));
            }
            if let Some(output) = before {
                stage.tell(result(output));
            }
            if reply == "last" {
                stage.tell(taken("e"));
            }
            let done = reply != "lost" || before == Some(&same);
            assert_eq!(asked(&mut stage).is_none(), done);
            if away {
                // Its call has the same number, and was answered the same way.
                stage.act(|app, w, cx| app.select("other".into(), w, cx));
                read(&mut stage, Some(&same));
            }
            reconnect(&mut stage);
            if away {
                stage.act(|app, w, cx| app.select("test".into(), w, cx));
            }
            read(&mut stage, after);
            assert_eq!(composed(&mut stage).0, "");
            let case = format!("{before:?} {after:?} {reply} {away}");
            assert_eq!(stage.shows("switch-draft"), kept, "{case}");
            if kept {
                let hint = hint(&mut stage);
                assert!(hint.contains("提交结果未知"), "{hint}");
                stage.click("switch-draft");
                assert_eq!(composed(&mut stage).0, "?\ntyped");
                assert!(!stage.shows("switch-draft"), "there is one copy");
            }
        }
    }
}

/// What tells that an answer counts can be gone from the history when that is
/// read again. So it is enough to have seen it once, wherever it was.
#[test]
fn an_answer_has_to_be_confirmed_once() {
    let [same, other] =
        ["typed", "other"].map(|text| json!([{"id":"q","selected":[],"custom":text}]));
    let settled = |call: &str, answers: &Value| {
        let row = json!({"callId":call,"answers":answers});
        json!({"active":[],"settled":[row]})
    };
    let page = |answers: Option<&Value>| {
        let records = answers.map(|answers| {
            let text = json!({"answers":answers}).to_string();
            let message = json!({"toolCallId":"c","content":[{"type":"text","text":text}]});
            json!({"event":{"seq":9,"type":"tool/result","data":{"message":message}}})
        });
        Timeline::snapshot(&json!({"records":Vec::from_iter(records)}))
    };
    let read = |stage: &mut Stage, answers: Option<&Value>, state: Value| {
        let history = page(answers);
        let epoch = stage.act(|app, _, _| app.epoch);
        let state = json!({"asOf":9,"userQuestions":state});
        stage.tell(Update::Snapshot(epoch, history, state));
    };
    let ways = [
        "read again",
        "an older page",
        "listed",
        "listed for another session",
        "listed for another call",
        "listed late",
        "listed in the end",
    ];
    for (answers, way, replied) in [&same, &other].into_iter().flat_map(|answers| {
        let case = move |replied| ways.map(|way| (answers, way, replied));
        [case(true), case(false)].concat()
    }) {
        let (mut stage, _jobs) = Stage::alone();
        // The session has gone on without this one.
        let late = ["listed late", "listed in the end"].contains(&way);
        if late && replied {
            continue;
        }
        if late {
            let rows = json!({"userQuestions":continued(&[("c", "?")])});
            stage.tell(Update::Projections(0, 8, rows));
        } else {
            let open = json!({"active":[{"callId":"c","state":"open","questions":choices("?")}]});
            stage.tell(Update::Projections(0, 8, json!({"userQuestions":open})));
            stage.tell(placed(question("e", "c", "?"), 8));
        }
        stage.click("answer-text");
        stage.write("typed");
        stage.click("submit-answer");
        if replied {
            stage.tell(taken("e"));
        }
        match way {
            "read again" => {
                enter(&mut stage, "other");
                stage.act(|app, w, cx| app.select("test".into(), w, cx));
                read(&mut stage, Some(answers), Value::Null);
            }
            "an older page" => load_older(&mut stage, 0, page(Some(answers))),
            "listed" | "listed late" | "listed for another call" => {
                let call = if way.ends_with("call") { "d" } else { "c" };
                let rows = json!({"userQuestions":settled(call, answers)});
                stage.tell(Update::Projections(0, 9, rows));
            }
            "listed for another session" => {
                stage.act(|app, w, cx| app.select("other".into(), w, cx));
                read(&mut stage, None, settled("c", answers));
            }
            _ => (),
        }
        reconnect(&mut stage);
        if way == "listed for another session" {
            stage.act(|app, w, cx| app.select("test".into(), w, cx));
        }
        let end = way == "listed in the end";
        let state = if end {
            settled("c", answers)
        } else {
            Value::Null
        };
        read(&mut stage, None, state);
        assert_eq!(composed(&mut stage).0, "", "{way} {replied}");
        let kept = answers == &other || way.contains("another");
        assert_eq!(stage.shows("switch-draft"), kept, "{way} {replied}");
    }
}

/// Write an answer to the question `e`. The Harness takes it, or says later
/// that it was not the first.
fn answer_typed(stage: &mut Stage) {
    stage.click("answer-text");
    stage.write("typed");
    stage.click("submit-answer");
    stage.tell(taken("e"));
}
/// What is left of an answer after the Harness says that it came too late.
fn left_over(stage: &mut Stage) -> String {
    let over = json!({"type":"cancel","eventId":"e"});
    stage.tell(Update::Interaction(over));
    composed(stage).0
}
/// What the call `c` returns when its question was answered with a text.
fn answered_with(text: &str) -> (&'static str, Value) {
    let text = json!({"answers":[{"id":"q","selected":[],"custom":text}]}).to_string();
    let message = json!({"toolCallId":"c","content":[{"type":"text","text":text}]});
    ("tool/result", json!({"turn":90,"step":1,"message":message}))
}
const TYPED: &str = "?\ntyped";

/// The id of a call can come again. What is listed for the earlier one says
/// nothing about this answer, even if it is the same.
#[test]
fn an_earlier_answer_does_not_confirm_the_next() {
    let list = |stage: &mut Stage, (seq, open, texts): (u64, bool, &[&str])| {
        let open = open.then(|| json!({"callId":"c","state":"open","questions":choices("?")}));
        let row = |text: &&str| {
            let answer = json!({"id":"q","selected":[],"custom":text});
            json!({"callId":"c","answers":[answer]})
        };
        let settled: Vec<_> = texts.iter().map(row).collect();
        let rows = json!({"active":Vec::from_iter(open),"settled":settled});
        stage.tell(Update::Projections(0, seq, json!({"userQuestions":rows})));
    };
    // The lists before the question of record 3, and those after the answer.
    type Lists = &'static [(u64, bool, &'static [&'static str])];
    let cases: [(Lists, Lists, &str); 9] = [
        (&[(3, true, &[])], &[(4, false, &["typed"])], ""),
        (&[(3, true, &[])], &[(4, false, &["other"])], TYPED),
        (
            &[(3, true, &["typed"])],
            &[(4, false, &["typed", "typed"])],
            "",
        ),
        // Somebody else was faster.
        (
            &[(3, true, &["typed"])],
            &[(4, false, &["typed", "other"])],
            TYPED,
        ),
        // And the next question got the same answer as this one.
        (&[(3, true, &[])], &[(4, false, &["other", "typed"])], TYPED),
        // It ended without an answer.
        (&[(3, true, &["typed"])], &[(4, false, &["typed"])], TYPED),
        // The list comes after the question, and is still about the earlier
        // one.
        (
            &[(0, true, &[])],
            &[
                (1, false, &["typed"]),
                (2, true, &["typed"]),
                (4, false, &["typed", "other"]),
            ],
            TYPED,
        ),
        (
            &[(0, true, &[])],
            &[(2, true, &["typed"]), (4, false, &["typed", "typed"])],
            "",
        ),
        // Nobody knows how many there were.
        (&[], &[(4, false, &["typed"])], TYPED),
    ];
    for (i, (before, after, left)) in cases.into_iter().enumerate() {
        let (mut stage, _jobs) = Stage::alone();
        before.iter().for_each(|rows| list(&mut stage, *rows));
        stage.tell(placed(question("e", "c", "?"), 3));
        answer_typed(&mut stage);
        after.iter().for_each(|rows| list(&mut stage, *rows));
        assert_eq!(left_over(&mut stage), left, "{i}");
    }
}

/// The same for what is in the history. Only the first result after the
/// question was asked is that of its call.
#[test]
fn the_result_of_another_call_does_not_confirm_an_answer() {
    let asks = || {
        let args = json!({"questions":choices("?")}).to_string();
        let call =
            json!({"turn":90,"step":1,"callId":"c","name":"ask_user_question","arguments":args});
        ("tool/call", call)
    };
    // A program can ask as well.
    let inside = |(_, data): (&str, Value)| {
        let content = &data["message"]["content"];
        let data = json!({"parentCallId":"d","subCallId":"c","name":"ask_user_question","content":content});
        ("tool/ptc-dispatch", data)
    };
    let cases = [
        (true, &["typed"][..], ""),
        (true, &["other"], TYPED),
        (true, &["other", "typed"], TYPED),
        // Without a position, nothing tells which one it is.
        (false, &["typed"], TYPED),
        (false, &["other"], TYPED),
    ];
    for (i, (known, later, left)) in cases.into_iter().cycle().take(10).enumerate() {
        let (mut stage, _jobs) = Stage::alone();
        for record in [asks(), answered_with("typed"), asks()] {
            next(&mut stage, record);
        }
        let position = last(&mut stage);
        let question = question("e", "c", "?");
        stage.tell(if known {
            placed(question, position)
        } else {
            question
        });
        answer_typed(&mut stage);
        for text in later {
            let result = answered_with(text);
            next(&mut stage, if i < 5 { result } else { inside(result) });
        }
        assert_eq!(left_over(&mut stage), left, "{i}");
    }
    // The first one can be on a page that is not loaded.
    for (missing, left) in [("typed", ""), ("other", TYPED)] {
        let (mut stage, _jobs) = Stage::alone();
        stage.tell(placed(question("e", "c", "?"), 900_003));
        answer_typed(&mut stage);
        let epoch = stage.act(|app, w, cx| {
            app.select("test".into(), w, cx);
            app.epoch
        });
        let mut newest = page_from(900_006, &[answered_with("typed")]);
        newest.before = Some(900_006);
        stage.tell(Update::Snapshot(epoch, newest, json!({"asOf":0})));
        let waiting = |stage: &mut Stage| stage.act(|app, _, _| app.desk.waiting());
        assert_eq!(waiting(&mut stage), 1, "{missing}");
        // This one starts with the record after the question.
        let mut older = page_from(900_004, &[answered_with(missing)]);
        older.before = Some(900_004);
        load_older(&mut stage, epoch, older);
        assert_eq!(waiting(&mut stage), usize::from(!left.is_empty()));
        assert_eq!(left_over(&mut stage), left, "{missing}");
    }
}

/// A question can come before its session is opened. Then its result comes
/// after what was read first, unless it was answered even before that.
#[test]
fn an_answer_is_confirmed_in_a_session_that_was_opened_later() {
    let opened = |stage: &mut Stage, session: &str| {
        stage.act(|app, w, cx| {
            app.select(session.into(), w, cx);
            app.epoch
        })
    };
    let read = |stage: &mut Stage, epoch, history| {
        stage.tell(Update::Snapshot(epoch, history, json!({"asOf":0})));
    };
    for (answered, result, left) in [
        ("after", "typed", ""),
        ("after", "other", TYPED),
        ("before", "typed", TYPED),
        ("meanwhile", "typed", TYPED),
    ] {
        let (mut stage, _jobs) = Stage::alone();
        enter(&mut stage, "other");
        stage.tell(question("e", "c", "?"));
        // The records of another session have other numbers.
        let epoch = opened(&mut stage, "other");
        read(&mut stage, epoch, page_from(900_000, &[runs("bash", "ls")]));
        let epoch = opened(&mut stage, "test");
        match answered {
            "before" => answer_typed(&mut stage),
            "meanwhile" => {
                stage.click("answer-text");
                stage.write("typed");
                stage.click("submit-answer");
            }
            _ => (),
        }
        let history = [answered_with("typed"), runs("bash", "ls")];
        read(&mut stage, epoch, page(&history));
        if answered == "after" {
            answer_typed(&mut stage);
        }
        next(&mut stage, answered_with(result));
        stage.tell(taken("e"));
        assert_eq!(left_over(&mut stage), left, "{answered} {result}");
    }
    // The session is open, and the question comes in front of its history,
    // which does not have all that came before the question.
    let (mut stage, _jobs) = Stage::alone();
    let epoch = opened(&mut stage, "test");
    stage.tell(placed(question("e", "c", "?"), 900_003));
    read(&mut stage, epoch, page(&[runs("bash", "ls")]));
    answer_typed(&mut stage);
    for record in [answered_with("typed"), runs("bash", "ls")] {
        next(&mut stage, record);
    }
    next(&mut stage, answered_with("other"));
    assert_eq!(left_over(&mut stage), TYPED);
}

/// Without the id of a call, there is nothing in the history to compare with.
/// A record can have an empty one.
#[test]
fn an_answer_without_a_call_is_not_looked_up() {
    let (mut stage, _jobs) = Stage::alone();
    let text = json!({"answers":[{"id":"q","selected":[],"custom":"typed"}]}).to_string();
    let message = json!({"toolCallId":"","content":[{"type":"text","text":text}]});
    stage.tell(unlisted("e", None));
    stage.click("answer-text");
    stage.write("typed");
    stage.click("submit-answer");
    stage.tell(taken("e"));
    next(&mut stage, ("tool/result", json!({"message":message})));
    stage.tell(Update::Interaction(json!({"type":"cancel","eventId":"e"})));
    assert_eq!(composed(&mut stage).0, "?\ntyped");
}

/// A call can have the number of an earlier one, which got the answer that is
/// selected from the start. Nobody has given it to this one.
#[test]
fn a_question_is_open_until_it_is_answered() {
    let answers = json!([{"id":"q","selected":["yes"]}]);
    let text = json!({"answers":answers}).to_string();
    let (mut stage, _jobs) = Stage::alone();
    stage.tell(question("e", "c", "?"));
    stage.tell(result(&text));
    let rows = json!({"active":[],"settled":[{"callId":"c","answers":answers}]});
    let rows = json!({"userQuestions":rows});
    stage.tell(Update::Projections(0, 9, rows));
    assert_eq!(asked(&mut stage).unwrap().0, "?");
}

/// If such a question is still open, it comes back with its text. Then a copy
/// would only be in the way, unless the user went on with it.
#[test]
fn text_for_an_unlisted_question_returns_with_it() {
    for (away, taken, edit) in [
        (false, false, ""),
        (true, false, ""),
        (false, true, ""),
        (true, true, ""),
        (false, true, "!"),
        (true, true, "!"),
    ] {
        let (mut stage, _jobs) = Stage::alone();
        stage.act(|app, _, _| {
            let earlier = Draft {
                text: "earlier".into(),
                ..Draft::default()
            };
            app.drafts.save("test", earlier);
        });
        stage.tell(unlisted("e", Some("t")));
        stage.act(|app, _, _| app.desk.asks[0].write("typed"));
        for said in ["", "something else"] {
            reconnect(&mut stage);
            if taken {
                stage.click("switch-draft");
                stage.write(edit);
            }
            if !said.is_empty() {
                stage.act(|app, _, _| app.error = said.into());
            }
            if away {
                enter(&mut stage, "other");
            }
            stage.tell(unlisted("e", Some("t")));
            if away {
                enter(&mut stage, "test");
            }
            let typed = stage.act(|app, _, _| app.desk.asks[0].draft().custom.clone());
            assert_eq!(typed, "typed");
            let (text, _, error) = composed(&mut stage);
            if edit.is_empty() {
                let said = if away { "" } else { said };
                assert_eq!((&*text, &*error), ("", said));
            } else {
                assert_eq!(text, format!("?\ntyped{edit}"));
            }
            let next = stage.act(|app, _, _| app.drafts.next("test").unwrap().text.clone());
            assert_eq!(next, "earlier", "the copy is still there");
            compose(&mut stage, "");
        }
    }
}

/// The user can have written the same words before. They are not a copy, so
/// they stay when the question is back with its text.
#[test]
fn a_question_leaves_the_same_words_alone() {
    let own = || Draft {
        text: "?\ntyped".into(),
        ..Draft::default()
    };
    for (kept, taken) in [(false, false), (false, true), (true, false), (true, true)] {
        let (mut stage, _jobs) = Stage::alone();
        if kept {
            stage.act(|app, _, _| app.drafts.save("test", own()));
        } else {
            compose(&mut stage, &own().text);
        }
        stage.tell(unlisted("e", Some("t")));
        stage.act(|app, _, _| app.desk.asks[0].write("typed"));
        reconnect(&mut stage);
        if taken {
            stage.click("switch-draft");
        }
        stage.tell(unlisted("e", Some("t")));
        stage.act(|app, _, cx| {
            assert_eq!(app.desk.asks[0].draft().custom, "typed");
            let mut left = [app.written(cx), app.drafts.restore("test")];
            left.sort_by_key(Draft::empty);
            assert!(left == [own(), Draft::default()], "there is one");
        });
    }
}

/// Once a copy is sent, it is a message like any other. If nobody knows whether
/// it arrived, it is still needed when the question is back.
#[test]
fn a_copy_that_was_sent_outlasts_its_question() {
    for (next, early) in [(false, false), (false, true), (true, false), (true, true)] {
        let (mut stage, jobs) = Stage::alone();
        stage.tell(unlisted("e", Some("t")));
        stage.act(|app, _, _| app.desk.asks[0].write("typed"));
        reconnect(&mut stage);
        enter(&mut stage, "test");
        stage.click("switch-draft");
        requests(&jobs);
        send(&mut stage);
        let (text, number) = messages(&jobs).remove(0);
        assert_eq!(text, "?\ntyped");
        if next {
            compose(&mut stage, "next");
        }
        if early {
            stage.tell(unlisted("e", Some("t")));
        }
        reply(&mut stage, false);
        if !early {
            stage.tell(unlisted("e", Some("t")));
        }
        let failed = stage.act(|app, _, cx| match next {
            true => app.drafts.restore("test"),
            false => app.written(cx),
        });
        assert_eq!((failed.text, failed.request), (text, Some(number)));
        assert!(failed.note.contains("timeout"), "{}", failed.note);
    }
}

/// The list tells about the questions of tool calls.
#[test]
fn a_lost_connection_copies_no_other_text() {
    for (ask, typed) in [
        (question("e", "call", "?"), "typed"),
        (unlisted("e", Some("t")), ""),
    ] {
        let (mut stage, _jobs) = Stage::alone();
        stage.tell(ask);
        stage.act(|app, _, _| app.desk.asks[0].write(typed));
        reconnect(&mut stage);
        assert_eq!(composed(&mut stage), Default::default());
        assert!(!stage.shows("switch-draft"));
    }
}

/// The news about a deadline can break off before the question is settled.
#[test]
fn a_lost_deadline_is_asked_for_again() {
    let (mut stage, jobs) = Stage::alone();
    let watches = |jobs: &Receiver<Job>| {
        let watches = jobs
            .try_iter()
            .filter(|job| matches!(job, Job::Watch(key, ..) if key == "ask:e"));
        watches.count()
    };
    stage.tell(question("e", "call", "?"));
    assert_eq!(watches(&jobs), 1);
    let left = |millis: u64| Some(json!({"remainingMs":millis}));
    stage.tell(Update::Watched("ask:e".into(), left(60_000)));
    stage.tell(Update::Watched("ask:e".into(), None));
    let wait = |stage: &mut Stage| stage.act(|app, _, _| app.desk.asks[0].wait.clone());
    assert_eq!(
        wait(&mut stage),
        Wait::None,
        "nobody knows the time any more"
    );
    stage.pump(100);
    assert_eq!(watches(&jobs), 1);
    stage.tell(Update::Watched("ask:e".into(), left(60_000)));
    assert!(matches!(wait(&mut stage), Wait::Continue(_)));
}

/// Nobody else ends this wait, so the session goes on when this client says
/// that the time is up: once, and for no other question.
#[test]
fn a_wait_ends_once_when_its_time_is_up() {
    let (mut stage, jobs) = Stage::alone();
    let news = |event: &str, frame| Update::Watched(format!("ask:{event}"), Some(frame));
    let over = || json!({"remainingMs":0});
    // The user is at this one.
    stage.tell(question("started", "1", "?"));
    stage.click("choice-1");
    stage.tell(news("started", over()));
    // Another client holds this one before anybody looks at the clock.
    stage.tell(question("held", "2", "?"));
    stage.hear(news("held", over()));
    stage.tell(news("held", json!({"held":true})));
    // This deadline belongs to the Harness.
    stage.tell(unlisted("not ours", Some("t")));
    stage.tell(news("not ours", over()));
    stage.tell(question("ours", "3", "?"));
    // Each time, the client looks at the clock once.
    let look = |stage: &mut Stage| {
        stage.cx.advance_clock(Duration::from_millis(500));
        stage.cx.run_until_parked();
        requests(&jobs)
    };
    let (start, time) = (Instant::now(), Duration::from_millis(200));
    stage.tell(news("ours", json!({"remainingMs":200})));
    let (told, mut sent) = (Instant::now(), Vec::new());
    while sent.is_empty() {
        let over = told.elapsed() >= time;
        sent = look(&mut stage);
        assert!(!over || !sent.is_empty(), "it waits on");
    }
    assert!(start.elapsed() >= time, "the user had more time");
    // Its reply can take a while, and the clock is still looked at.
    for _ in 0..3 {
        sent.extend(look(&mut stage));
    }
    assert_eq!(sent.len(), 1, "{sent:?}");
    let (method, args) = &sent[0];
    let outcome = &args["outcome"];
    assert_eq!(
        (*method, &args["eventId"], &outcome["kind"]),
        ("$events/result", &json!("ours"), &json!("rejected"))
    );
    assert_eq!(outcome["error"]["code"], "ASK_TIMED_OUT");
}

/// The Harness enforces some deadlines itself, until it agrees to wait.
#[test]
fn a_deadline_of_the_harness_stops_when_it_agrees() {
    let (mut stage, jobs) = Stage::alone();
    stage.tell(Update::Interaction(
        json!({"type":"waterfall","event":"user-questions/request","eventId":"e",
        "agentId":"test","request":{"questions":choices("?"),"timeout":{"id":"t"}}}),
    ));
    let left = Some(json!({"remainingMs":60_000}));
    stage.tell(Update::Watched("ask:e".into(), left));
    let holds = |jobs: &Receiver<Job>| {
        let sent = requests(jobs).into_iter();
        sent.filter(|(method, _)| *method == "userQuestions/holdTimeout")
            .count()
    };
    let ticks = |stage: &mut Stage| stage.act(|app, _, _| app.desk.asks[0].wait != Wait::Held);
    let reply = |stage: &mut Stage, result| {
        stage.tell(Update::Long(
            "ask:e".into(),
            "userQuestions/holdTimeout",
            result,
        ));
    };
    stage.click("choice-1");
    stage.click("choice-0");
    assert_eq!(holds(&jobs), 1);
    for refused in [Ok(json!(false)), Err(anyhow::anyhow!("timeout"))] {
        reply(&mut stage, refused);
        assert!(ticks(&mut stage), "the card promised to wait");
        stage.click("choice-1");
        assert_eq!(holds(&jobs), 1);
    }
    reply(&mut stage, Ok(json!(true)));
    assert!(!ticks(&mut stage));
    // The Harness ends the news when nothing can change any more.
    stage.tell(Update::Watched("ask:e".into(), None));
    assert!(!ticks(&mut stage));
}

/// A question with its own card.
fn decision(question: Value) -> Update {
    Update::Interaction(
        json!({"type":"waterfall","event":"user-questions/request","eventId":"e",
        "agentId":"test","request":{"questions":[question]}}),
    )
}
/// The answer to it.
fn decided(label: &str) -> Value {
    let value = json!({"answers":[{"id":"q","selected":[label]}]});
    json!({"clientId":"window","eventId":"e","outcome":{"kind":"result","value":value}})
}

/// Each button sends what it says, and only once.
#[test]
fn a_button_sends_the_decision_that_it_names() {
    let sends = |question: &Value, buttons: &[&str]| {
        let (mut stage, jobs) = Stage::alone();
        stage.tell(decision(question.clone()));
        for button in buttons.iter().chain(buttons.last()) {
            stage.click(&format!("text {button}"));
        }
        let mut sent = requests(&jobs);
        assert_eq!(sent.len(), 1, "{buttons:?}");
        assert_eq!(sent[0].0, "$events/result");
        sent.remove(0).1
    };
    let plan = json!({"id":"q","question":"?","detail":"步骤",
        "intent":{"kind":"plan-review","approve":"run"},"options":[{"label":"run"}]});
    assert_eq!(sends(&plan, &["同意执行"]), decided("run"));
    let refused = &sends(&plan, &["要求修改"])["outcome"];
    assert_eq!(
        (&refused["kind"], &refused["error"]["code"]),
        (&json!("rejected"), &json!("ASK_CANCELLED"))
    );
    for (app, remember) in [("app", "记住对此应用的选择"), ("", "记住我的选择")] {
        let mut consent = json!({"id":"q","question":"?","intent":{"kind":"approval",
            "approve":"yes","reject":"no","subject":{"name":app},
            "remember":{"approve":"always","reject":"never"}}});
        for (button, once, kept) in [("允许", "yes", "always"), ("拒绝", "no", "never")] {
            assert_eq!(sends(&consent, &[button]), decided(once));
            assert_eq!(sends(&consent, &[remember, button]), decided(kept));
            let back = [remember, remember, button];
            assert_eq!(sends(&consent, &back), decided(once));
        }
        consent["intent"]["remember"] = Value::Null;
        let (mut stage, _jobs) = Stage::alone();
        stage.tell(decision(consent));
        assert!(stage.shows("text 允许") && !stage.shows(&format!("text {remember}")));
    }
}

/// A card can end while its button is held, or after the first half of a
/// double click. The next one, which nobody has read yet, is in its place then.
#[test]
fn a_click_on_one_card_decides_nothing_on_the_next() {
    let plan = json!({"id":"q","question":"?","detail":"步骤",
        "intent":{"kind":"plan-review","approve":"run"},"options":[{"label":"run"}]});
    let consent = json!({"id":"q","question":"?","intent":{"kind":"approval",
        "approve":"yes","reject":"no","subject":{"name":"app"}}});
    let question = choices("?")[0].clone();
    for (buttons, question) in [
        (&["allow", "deny"][..], Value::Null),
        (&["submit-answer", "skip-question", "dismiss-ask"], question),
        (&["text 同意执行", "text 要求修改"], plan),
        (&["text 允许", "text 拒绝"], consent),
    ] {
        for (button, twice) in buttons
            .iter()
            .flat_map(|button| [(button, false), (button, true)])
        {
            let (mut stage, jobs) = Stage::alone();
            for event in ["a", "b"] {
                if question.is_null() {
                    guarded(&mut stage, event, "bash", json!({"command":"ls"}));
                    continue;
                }
                let Update::Interaction(mut ask) = decision(question.clone()) else {
                    unreachable!();
                };
                ask["eventId"] = json!(event);
                stage.tell(Update::Interaction(ask));
            }
            // The first approval is on top, and the last question.
            let (shown, next) = match question.is_null() {
                true => ("a", "b"),
                false => ("b", "a"),
            };
            let at = stage.place(button).center();
            if twice {
                stage.click_at(at);
                assert_eq!(answers(&jobs)[0]["eventId"], shown, "{button}");
                let taken = Update::Answered("window".into(), shown.into(), Ok(Value::Null));
                stage.tell(taken);
                stage.click_again_at(at);
            } else {
                stage.press_at(at);
                stage.tell(Update::Interaction(
                    json!({"type":"cancel","eventId":shown}),
                ));
                stage.release_at(at);
            }
            assert_eq!(answers(&jobs), [] as [Value; 0], "{button} {twice}");
            stage.click_at(at);
            assert_eq!(answers(&jobs)[0]["eventId"], next, "{button} {twice}");
        }
    }
    // The next question of the same request comes with a choice as well.
    for button in ["submit-answer", "skip-question"] {
        let (mut stage, jobs) = Stage::alone();
        let mut both = [choices("1")[0].clone(), choices("2")[0].clone()];
        both[1]["id"] = json!("r");
        stage.tell(Update::Interaction(
            json!({"type":"waterfall","event":"user-questions/request","eventId":"e",
            "agentId":"test","request":{"questions":both}}),
        ));
        let at = stage.place(button).center();
        stage.click_at(at);
        stage.click_again_at(at);
        assert_eq!(asked(&mut stage).unwrap(), ("2".into(), false), "{button}");
        assert_eq!(answers(&jobs), [] as [Value; 0], "{button}");
        stage.click_at(at);
        assert_eq!(answers(&jobs).len(), 1, "{button}");
    }
}

/// After the last card, the composer is back in that place, with its draft.
#[test]
fn a_double_click_on_the_last_card_does_not_reach_the_composer() {
    let sent = |jobs: &Receiver<Job>| -> Vec<&'static str> {
        let name = |job| match job {
            Job::Prompt(..) => "a message",
            Job::Call(method, ..) | Job::Long(_, method, ..) => method,
            _ => "something else",
        };
        jobs.try_iter().map(name).collect()
    };
    for (button, does) in [
        ("send", "a message"),
        ("cancel", "session/cancel"),
        ("plan-mode", "commands/execute"),
    ] {
        let (mut stage, jobs) = Stage::alone();
        planning(&mut stage, PLAN);
        stage.act(|app, _, _| app.running = true);
        compose(&mut stage, "not finished");
        guarded(&mut stage, "a", "bash", json!({"command":"ls"}));
        stage.click("allow");
        assert_eq!(answers(&jobs).len(), 1);
        let taken = Update::Answered("window".into(), "a".into(), Ok(Value::Null));
        stage.tell(taken);
        stage.click_again(button);
        assert_eq!(sent(&jobs), [""; 0], "{button}");
        stage.click(button);
        assert_eq!(sent(&jobs), [does]);
    }
}

/// A plan is shown in full, whatever its code blocks are called.
#[test]
fn a_plan_hides_no_block() {
    for language in ["action-card", "json"] {
        let (mut stage, jobs) = Stage::alone();
        let command = "cd /srv/data\nrm -r old && echo done";
        let plan = format!("步骤\n\n```{language}\n{command}\n```\n");
        stage.tell(decision(json!({"id":"q","question":"?","detail":plan,
            "intent":{"kind":"plan-review","approve":"ok"},"options":[{"label":"ok"}]})));
        let (body, shown) = (stage.place("plan-body"), stage.place(command));
        let inside = body.contains(&shown.origin) && body.contains(&shown.bottom_right());
        assert!(inside, "{language}: {shown:?} in {body:?}");
        assert!(shown.size.height >= gpui::px(2. * crate::chat::LINE));
        stage.click("text 同意执行");
        assert_eq!(requests(&jobs), [("$events/result", decided("ok"))]);
    }
}

fn plugins(stage: &mut Stage, reply: (&str, &'static str, Value)) {
    let (subject, method, value) = reply;
    stage.tell(Update::Long(subject.into(), method, Ok(value)));
}
/// The plugins page, with one package that can be installed from the list.
fn open_plugins(stage: &mut Stage) {
    stage.act(|app, _, cx| app.panel(crate::Panel::Plugins, cx));
    let list = json!([{"name":"other","official":true,"availability":"missing",
        "installTarget":{"spec":"other@2"}},{"name":"one","installed":true,"enabled":true}]);
    stage.tell(Update::Response("pluginManager/listBundles", 0, Ok(list)));
}

/// Each plugin chooses its own title, also that of another one.
#[test]
fn plugins_with_one_title_can_be_told_apart() {
    let (mut stage, _jobs) = Stage::alone();
    stage.act(|app, _, cx| app.panel(crate::Panel::Plugins, cx));
    let named = |name: &str, rest: Value| {
        let mut plugin = json!({"name":name,"meta":{"title":{"zh":"日历"}},
            "installed":true,"enabled":true,"removable":true});
        plugin
            .as_object_mut()
            .unwrap()
            .extend(rest.as_object().unwrap().clone());
        plugin
    };
    let list = json!([
        named(
            "calendar",
            json!({"availability":"installation","installTarget":{"spec":"x@1"}})
        ),
        named(
            "calendar-2",
            json!({"availability":"profile","source":"git+https://me:secret@git.example/x.git"})
        ),
        named(
            "calendar-3",
            json!({"availability":"profile","source":"git+ssh://me:secret@git.example/x.git"})
        ),
        named(
            "calendar-4",
            json!({"availability":"missing","installed":false,"official":true,
            "installTarget":{"spec":"calendar-4@2.0.0"}})
        ),
    ]);
    stage.tell(Update::Response("pluginManager/listBundles", 0, Ok(list)));
    let lines = [
        "包名 calendar · 来源 随 DSH 提供",
        "包名 calendar-2 · 来源 git+https://git.example/x.git",
        "包名 calendar-3 · 来源 git+ssh://me@git.example/x.git",
        "包名 calendar-4 · 来源 calendar-4@2.0.0",
    ];
    for line in lines {
        assert!(stage.shows(&format!("text {line}")), "{line}");
    }
    let asked = |stage: &mut Stage| lines.map(|line| stage.shows(&format!("about {line}")));
    assert_eq!(asked(&mut stage), [false; 4]);
    stage.click("switch-calendar-2");
    assert_eq!(asked(&mut stage), [false, true, false, false]);
    stage.click("switch-calendar");
    assert_eq!(asked(&mut stage), [true, false, false, false]);
    stage.click("bundle-calendar-3");
    assert_eq!(asked(&mut stage), [false; 4]);
    stage.click("remove-bundle");
    assert_eq!(asked(&mut stage), [false, false, true, false]);
}

/// The address can name another package by the time it is installed. That of a
/// registry is asked for by the version on screen, and a folder is checked.
#[test]
fn the_version_on_the_card_is_the_one_that_is_installed() {
    const INSTALL: &str = "pluginManager/installBundle";
    // It is needed there, and nobody else has to see it.
    let registry = "https://me:secret@npm.example.com/";
    let found = |kind: &str, rest: Value| {
        let mut found = json!({"status":"accepted","kind":kind,"bundle":true,
            "registry":registry,"name":"real","version":"1.2.3"});
        found
            .as_object_mut()
            .unwrap()
            .extend(rest.as_object().unwrap().clone());
        found
    };
    let expected = json!({"name":"real","version":"1.2.3"});
    let unknown = json!({"bundle":null,"name":null,"version":null});
    for (typed, found, spec, expected) in [
        (
            "real@^1",
            found("registry", json!({})),
            "real@1.2.3",
            Value::Null,
        ),
        ("/real", found("path", json!({})), "/real", expected),
        (
            "/real",
            found("path", json!({"version":null})),
            "/real",
            Value::Null,
        ),
        (
            "github:a/real",
            found("git", unknown.clone()),
            "github:a/real",
            Value::Null,
        ),
        (
            "git+https://me:secret@example.com/real",
            found("git", unknown),
            "git+https://me:secret@example.com/real",
            Value::Null,
        ),
    ] {
        let (mut stage, jobs) = Stage::alone();
        open_plugins(&mut stage);
        stage.click("add-bundle");
        stage.write(typed);
        stage.click("inspect-spec");
        plugins(&mut stage, (typed, "pluginManager/inspect", found));
        let shown = stage.shows("text v1.2.3 · 首选源 https://npm.example.com/");
        assert_eq!(shown, typed == "real@^1", "only a registry is a source");
        let address = stage.shows("text git+https://example.com/real");
        assert_eq!(address, typed.starts_with("git+"), "this is its title");
        for approved in [Value::Null, json!(["dep@1"])] {
            requests(&jobs);
            let button = match approved.is_null() {
                true => "install-bundle",
                false => "approve-builds",
            };
            stage.click_again(button);
            assert!(requests(&jobs).is_empty(), "nobody has read it yet");
            stage.click(button);
            let (method, mut args) = requests(&jobs).remove(0);
            assert_eq!(method, INSTALL);
            args["options"]
                .as_object_mut()
                .unwrap()
                .remove("requestId")
                .unwrap();
            let mut wanted = json!({"spec":spec,"options":{"enabled":true,"registry":registry}});
            for (key, value) in [("expected", &expected), ("approvedBuilds", &approved)] {
                if !value.is_null() {
                    wanted["options"][key] = value.clone();
                }
            }
            assert_eq!(args, wanted);
            let blocked = json!({"application":"failed","stage":"install","target":typed,
                "packageResult":{"kind":"build-blocked"},"pendingBuilds":["dep@1"]});
            plugins(&mut stage, (spec, INSTALL, blocked));
        }
    }
}

/// Who can install a package may not be the only one who sees the screen. A
/// login is there while the user writes it, and when they ask for it.
#[test]
fn a_checked_address_does_not_show_its_login() {
    let secret = "git+https://me:secret@example.com/real";
    let address = "git+https://example.com/real";
    let found = json!({"status":"accepted","kind":"git","bundle":null,"registry":"r",
        "host":"example.com"});
    let refused = json!({"status":"refused","problem":"network"});
    for reply in [
        Ok(found.clone()),
        Ok(refused),
        Err(anyhow::anyhow!("timeout")),
    ] {
        let (mut stage, jobs) = Stage::alone();
        open_plugins(&mut stage);
        stage.click("add-bundle");
        stage.write(secret);
        assert!(stage.shows("spec") && !stage.shows("edit-spec"));
        // It is the same for a check that is started with Enter.
        stage.key("enter");
        let shown = format!("text {address}");
        let hidden = |stage: &mut Stage| stage.shows(&shown) && !stage.shows("spec");
        assert!(hidden(&mut stage) && !stage.shows("edit-spec"), "it runs");
        stage.tell(Update::Long(secret.into(), "pluginManager/inspect", reply));
        assert!(hidden(&mut stage));
        // What is typed now has nowhere to go.
        stage.write("x");
        requests(&jobs);
        stage.click("inspect-spec");
        assert_eq!(requests(&jobs)[0].1, json!({"spec":secret}));
        plugins(&mut stage, (secret, "pluginManager/inspect", found.clone()));
        assert!(stage.shows("text 登录信息已隐藏"));
        stage.act(|_, w, cx| w.blur(cx));
        stage.click("edit-spec");
        assert!(stage.shows("spec") && !stage.shows("edit-spec"));
        // To look at it changes nothing. To write there does.
        assert!(stage.shows("install-bundle"));
        stage.write("2");
        assert!(stage.shows("spec") && !stage.shows("install-bundle"));
        stage.key("enter");
        assert_eq!(requests(&jobs)[0].1, json!({"spec":format!("{secret}2")}));
    }
    // There is nothing to hide in the others.
    let (mut stage, _jobs) = Stage::alone();
    open_plugins(&mut stage);
    stage.click("add-bundle");
    stage.write(address);
    stage.click("inspect-spec");
    assert!(stage.shows("spec"));
    plugins(&mut stage, (address, "pluginManager/inspect", found));
    assert!(stage.shows("spec") && !stage.shows("edit-spec"));
}

/// An address can be written so that it seems to name another host.
#[test]
fn the_host_that_a_plugin_comes_from_is_shown() {
    let (mut stage, _jobs) = Stage::alone();
    open_plugins(&mut stage);
    stage.click("add-bundle");
    for (typed, kind, host, shown) in [
        (
            "git+https://source.example#topic@branch/v2",
            "git",
            json!("source.example"),
            "git+https://source.example#topic@branch/v2",
        ),
        (
            "https://me:p ss@source.example:8443/x.tgz",
            "tarball",
            json!("source.example:8443"),
            "https://source.example:8443/x.tgz",
        ),
        ("github:a/real", "git", json!("github.com"), "github:a/real"),
        ("/real.tgz", "tarball", Value::Null, "/real.tgz"),
    ] {
        let found =
            json!({"status":"accepted","kind":kind,"bundle":null,"registry":"r","host":host});
        plugins(&mut stage, (typed, "pluginManager/inspect", found));
        assert!(stage.shows(&format!("text {shown}")), "{typed}");
        let told = format!("text 下载自 {}", host.as_str().unwrap_or(""));
        assert_eq!(stage.shows(&told), host.is_string(), "{typed}");
    }
    // However long it is, all of it is there.
    let typed = format!("git+https://source.example/{}#v2", "long/".repeat(80));
    let found = json!({"status":"accepted","kind":"git","bundle":null,"registry":"r",
        "host":"source.example"});
    plugins(&mut stage, (&typed, "pluginManager/inspect", found));
    let (title, button) = (
        stage.place(&format!("text {typed}")),
        stage.place("install-bundle"),
    );
    assert!(title.right() <= button.left(), "{title:?} {button:?}");
}

/// Nobody checked what is in the field now.
#[test]
fn a_check_ends_when_the_address_is_changed() {
    let (mut stage, jobs) = Stage::alone();
    open_plugins(&mut stage);
    stage.click("add-bundle");
    stage.write("mine");
    stage.click("inspect-spec");
    let found = json!({"status":"accepted","kind":"registry","bundle":{},"name":"mine",
        "version":"1","registry":"https://registry.npmjs.org"});
    plugins(&mut stage, ("mine", "pluginManager/inspect", found.clone()));
    let at = stage.place("install-bundle").center();
    requests(&jobs);
    stage.click("spec");
    assert!(stage.shows("install-bundle"), "it is still the same");
    stage.write("2");
    assert!(!stage.shows("install-bundle") && !stage.shows("text v1"));
    stage.click_at(at);
    assert!(requests(&jobs).is_empty());
    // Another check is for the new one, and a late reply to the first is not.
    stage.click("inspect-spec");
    assert_eq!(
        requests(&jobs),
        [("pluginManager/inspect", json!({"spec":"mine2"}))]
    );
}

/// What pnpm says about a registry can name who reads it.
#[test]
fn a_refusal_shows_no_login() {
    let (mut stage, _jobs) = Stage::alone();
    open_plugins(&mut stage);
    stage.click("add-bundle");
    stage.write("x");
    stage.click("inspect-spec");
    let why = json!({"status":"refused","problem":"unknown",
        "reason":"GET https://me:secret@npm.example.com/x: 500"});
    plugins(&mut stage, ("x", "pluginManager/inspect", why));
    assert!(stage.shows("text GET https://npm.example.com/x: 500"));
}

/// What is no longer there has to be checked again.
#[test]
fn a_plugin_that_changed_is_checked_again() {
    let (mut stage, _jobs) = Stage::alone();
    open_plugins(&mut stage);
    stage.click("add-bundle");
    stage.write("/real");
    let changed = "包名或版本与检查时不同，请重新检查。";
    for (code, reason, again) in [
        ("operation-error", "no space", false),
        ("unexpected-package", changed, true),
    ] {
        stage.click("inspect-spec");
        let found = json!({"status":"accepted","kind":"path","bundle":true,"registry":null,
            "name":"real","version":"1.2.3"});
        plugins(&mut stage, ("/real", "pluginManager/inspect", found));
        stage.click("install-bundle");
        let failed = json!({"application":"failed","stage":"install",
            "error":{"code":code,"diagnostic":"no space"}});
        plugins(&mut stage, ("/real", "pluginManager/installBundle", failed));
        assert_eq!(stage.shows("install-bundle"), !again);
        assert!(stage.shows(&format!("text 安装失败 · {reason}")), "{code}");
    }
}

/// What is installed is what was checked and shown.
#[test]
fn the_plugin_on_the_card_is_the_one_that_is_installed() {
    let (mut stage, jobs) = Stage::alone();
    let installs = |stage: &mut Stage, button: &str| {
        requests(&jobs);
        stage.click(button);
        let sent = requests(&jobs).into_iter();
        sent.filter(|(method, _)| *method == "pluginManager/installBundle")
            .map(|(_, args)| {
                (
                    args["spec"].clone(),
                    args["options"]["approvedBuilds"].clone(),
                )
            })
            .collect::<Vec<_>>()
    };
    open_plugins(&mut stage);
    stage.click("add-bundle");
    stage.write("mine");
    stage.click("inspect-spec");
    requests(&jobs);
    // The list stays on screen while the package is checked.
    stage.click("get-other");
    assert!(requests(&jobs).is_empty());
    let found = json!({"status":"accepted","kind":"registry","bundle":true,
        "registry":"https://registry.npmjs.org","name":"mine","version":"1"});
    plugins(&mut stage, ("mine", "pluginManager/inspect", found));
    let retyped = |stage: &mut Stage| {
        stage.act(|app, w, cx| {
            let spec = app.bundles.spec.clone();
            spec.update(cx, |input, cx| input.set_value("changed", w, cx));
        });
    };
    retyped(&mut stage);
    let sent = installs(&mut stage, "install-bundle");
    assert_eq!(sent, [(json!("mine@1"), Value::Null)]);
    let blocked = json!({"application":"failed","stage":"install","target":"mine@1",
        "packageResult":{"kind":"build-blocked"},"pendingBuilds":["dep@1","@a/b@2"]});
    plugins(
        &mut stage,
        ("mine@1", "pluginManager/installBundle", blocked),
    );
    retyped(&mut stage);
    // The scripts that are allowed are those on screen, and the user knows
    // what they can do.
    let risk = "允许后，脚本会以你的权限在本机运行，授权保存在当前 profile，\
                之后不再询问。只在信任这些包时允许。";
    stage.above("approve-builds", &["dep@1", "@a/b@2", risk]);
    let sent = installs(&mut stage, "approve-builds");
    assert_eq!(sent, [(json!("mine@1"), json!(["dep@1", "@a/b@2"]))]);
}

/// A reply can bring something else while the button is held. Nobody has read
/// that yet.
#[test]
fn a_press_does_not_install_what_came_after_it() {
    let found = |version: &str| {
        json!({"status":"accepted","kind":"registry","bundle":true,"name":"mine",
            "registry":"https://registry.npmjs.org","version":version})
    };
    let blocked = |script: &str| {
        json!({"application":"failed","stage":"install","target":"mine@1",
            "packageResult":{"kind":"build-blocked"},"pendingBuilds":[script]})
    };
    const INSTALL: &str = "pluginManager/installBundle";
    for (button, method, replies) in [
        (
            "install-bundle",
            "pluginManager/inspect",
            [found("1"), found("2")],
        ),
        ("approve-builds", INSTALL, [blocked("a@1"), blocked("b@1")]),
    ] {
        for (reply, counts) in replies.iter().zip([1, 0]) {
            let (mut stage, jobs) = Stage::alone();
            open_plugins(&mut stage);
            stage.click("add-bundle");
            plugins(&mut stage, ("mine", method, replies[0].clone()));
            let at = stage.place(button).center();
            stage.press_at(at);
            plugins(&mut stage, ("mine", method, reply.clone()));
            assert_eq!(stage.place(button).center(), at);
            requests(&jobs);
            stage.release_at(at);
            let mut sent = requests(&jobs);
            sent.retain(|(method, _)| *method == INSTALL);
            assert_eq!(sent.len(), counts, "{button} {reply}");
        }
    }
}

/// Without a connection nothing starts, so nothing may wait for a reply.
#[test]
fn plugins_can_be_checked_again_after_a_lost_connection() {
    let (mut stage, _jobs) = Stage::alone();
    open_plugins(&mut stage);
    stage.click("add-bundle");
    stage.write("mine");
    let jobs = stage.act(|app, _, _| app.jobs.take());
    stage.click("inspect-spec");
    assert!(!stage.act(|app, _, _| app.bundles.is_busy()));
    stage.act(|app, _, _| app.jobs = jobs);
    stage.click("inspect-spec");
    assert!(stage.act(|app, _, _| app.bundles.is_busy()));
}

/// A question that was already on screen does not start a second change.
#[test]
fn plugins_change_one_at_a_time() {
    let (mut stage, jobs) = Stage::alone();
    open_plugins(&mut stage);
    stage.click("switch-one");
    assert!(stage.shows("confirm-bundle"));
    stage.click("get-other");
    assert!(!stage.shows("confirm-bundle"));
    requests(&jobs);
    stage.act(|app, _, cx| app.change_bundle(cx));
    assert!(requests(&jobs).is_empty());
    let found = json!({"status":"accepted","kind":"registry","bundle":true,
        "registry":"https://registry.npmjs.org","name":"other","version":"2"});
    plugins(&mut stage, ("other@2", "pluginManager/inspect", found));
    stage.click_again("confirm-bundle");
    assert!(requests(&jobs).is_empty(), "nobody has read it yet");
    stage.click("confirm-bundle");
    assert_eq!(requests(&jobs)[0].0, "pluginManager/setBundleEnabled");
    // Two clicks can arrive before the button is gone.
    let (mut stage, jobs) = Stage::alone();
    open_plugins(&mut stage);
    requests(&jobs);
    stage.act(|app, _, cx| {
        app.install(json!({"spec":"mine"}), Vec::new(), cx);
        app.install(json!({"spec":"mine"}), Vec::new(), cx);
    });
    let sent = requests(&jobs);
    assert_eq!(sent.len(), 1);
    stage.click("stop-install");
    let id = &sent[0].1["options"]["requestId"];
    assert_eq!(&requests(&jobs)[0].1["requestId"], id);
}

/// The list can name another package while the button is held, or right in
/// front of the click.
#[test]
fn a_plugin_is_confirmed_as_it_was_shown() {
    let list = |title: &str, source: &str| {
        let list = json!([{"name":"calendar","meta":{"title":{"zh":title}},"source":source,
            "installed":true,"enabled":false}]);
        Update::Response("pluginManager/listBundles", 0, Ok(list))
    };
    let seen = ("日历", "calendar@1");
    let others = [seen, ("日记", "calendar@1"), ("日历", "calendar@2")];
    for (title, source, held) in others.iter().flat_map(|(title, source)| {
        let case = |held| (*title, *source, held);
        [case(true), case(false)]
    }) {
        let (mut stage, jobs) = Stage::alone();
        stage.act(|app, _, cx| app.panel(crate::Panel::Plugins, cx));
        stage.tell(list(seen.0, seen.1));
        stage.click("switch-calendar");
        requests(&jobs);
        let at = stage.place("confirm-bundle").center();
        if held {
            stage.press_at(at);
            stage.tell(list(title, source));
            stage.release_at(at);
        } else {
            stage.early_click_at(at, |app, w, cx| {
                app.apply(list(title, source), w, cx);
            });
        }
        let same = (title, source) == seen;
        assert_eq!(requests(&jobs).len(), usize::from(same), "{title} {source}");
        if !same {
            assert!(stage.shows(&format!("about 包名 calendar · 来源 {source}")));
            stage.click_at(at);
            assert_eq!(requests(&jobs)[0].0, "pluginManager/setBundleEnabled");
        }
    }
}

/// Documentation that arrives late does not describe the next package, nor
/// the next version of the same one.
#[test]
fn documentation_belongs_to_the_open_page() {
    let (mut stage, jobs) = Stage::alone();
    open_plugins(&mut stage);
    let shown = |stage: &mut Stage| stage.act(|app, _, _| app.bundles.documentation());
    let read = "pluginManager/readBundleDetail";
    let text = |code: &str| json!({"markdown":format!("```\n{code}\n```")});
    let ids = ["first", "second", "second"].map(|name| {
        stage.act(|app, _, cx| app.open_bundle(name, cx));
        let sent = jobs.try_iter().find_map(|job| match job {
            Job::Long(id, "pluginManager/readBundleDetail", ..) => Some(id),
            _ => None,
        });
        sent.unwrap()
    });
    plugins(&mut stage, (&ids[0], read, text("of the first")));
    plugins(&mut stage, (&ids[1], read, text("of version 1")));
    assert_eq!(shown(&mut stage), None);
    // It can contain long code, which is colored in the background.
    stage.slow();
    let reply = Ok(text("of version 2"));
    stage.hear(Update::Long(ids[2].clone(), read, reply));
    let now = |stage: &mut Stage| stage.poke(|app, _, _| app.bundles.documentation());
    assert_eq!(now(&mut stage), None);
    assert_eq!(shown(&mut stage), None);
    assert_eq!(shown(&mut stage).unwrap(), "of version 2");
    plugins(&mut stage, (&ids[1], read, text("of version 1")));
    assert_eq!(shown(&mut stage).unwrap(), "of version 2");
}

/// The list can name another version while the page is open, and while its text
/// is still on its way.
#[test]
fn documentation_belongs_to_the_listed_version() {
    let read = "pluginManager/readBundleDetail";
    let text = |code: &str| json!({"markdown":format!("```\n{code}\n```")});
    let shown = |stage: &mut Stage| stage.act(|app, _, _| app.bundles.documentation());
    let listed = |stage: &mut Stage, entry: Option<&Value>| {
        let list = json!(entry.into_iter().collect::<Vec<_>>());
        stage.tell(Update::Response("pluginManager/listBundles", 0, Ok(list)));
    };
    let first = json!({"name":"one","installed":true,"version":"1","source":"one@1"});
    for (key, value) in [
        ("version", json!("2")),
        ("source", json!("git+https://git.example/one.git#2")),
        ("installTarget", json!({"spec":"one@2","version":"2"})),
        ("availability", json!("profile")),
    ] {
        for (loaded, gone) in [(false, false), (true, false), (true, true)] {
            let (mut stage, jobs) = Stage::alone();
            let asked = || {
                let read = jobs.try_iter().filter_map(|job| match job {
                    Job::Long(id, method, args, _) if method == read => {
                        assert_eq!(args["name"], "one");
                        Some(id)
                    }
                    _ => None,
                });
                read.last()
            };
            open_plugins(&mut stage);
            listed(&mut stage, Some(&first));
            stage.click("bundle-one");
            let old = asked().unwrap();
            // The same one again changes nothing.
            listed(&mut stage, Some(&first));
            assert_eq!(asked(), None);
            if loaded {
                plugins(&mut stage, (&old, read, text("old")));
                listed(&mut stage, Some(&first));
                assert_eq!(shown(&mut stage).unwrap(), "old");
            }
            if gone {
                listed(&mut stage, None);
            }
            let mut next = first.clone();
            next[key] = value.clone();
            listed(&mut stage, Some(&next));
            let new = asked().expect(key);
            plugins(&mut stage, (&old, read, text("late")));
            assert_eq!(shown(&mut stage), None, "{key}");
            plugins(&mut stage, (&new, read, text("new")));
            assert_eq!(shown(&mut stage).unwrap(), "new", "{key}");
        }
    }
}

/// A terminal is only connected while it can be seen.
#[test]
fn terminals_follow_what_is_on_screen() {
    let (mut stage, _jobs) = Stage::alone();
    let linked = |stage: &mut Stage| {
        stage.shows("");
        stage.act(|app, _, cx| app.shells.read(cx).linked())
    };
    let open = |stage: &mut Stage, panel| stage.act(|app, _, cx| app.panel(panel, cx));
    stage.act(|app, _, _| app.url = "http://127.0.0.1:1/?token=a".into());
    open(&mut stage, crate::Panel::Settings);
    stage.act(|app, w, cx| app.toggle_terminal(w, cx));
    assert!(!linked(&mut stage), "a shell would start unseen");
    open(&mut stage, crate::Panel::Chat);
    stage.act(|app, w, cx| app.toggle_terminal(w, cx));
    assert!(linked(&mut stage));
    open(&mut stage, crate::Panel::Plugins);
    assert!(!linked(&mut stage), "nobody reads its output");
    open(&mut stage, crate::Panel::Trace);
    assert!(linked(&mut stage));
    stage.act(|app, _, cx| app.open_detail("title".into(), "text".into(), cx));
    assert!(!linked(&mut stage));
    // A narrow window has no room for it beside the sidebar.
    let (mut stage, _jobs) = Stage::sized(800., 700.);
    stage.act(|app, w, cx| {
        app.url = "http://127.0.0.1:1/?token=a".into();
        app.toggle_terminal(w, cx);
    });
    assert!(linked(&mut stage));
    stage.act(|app, _, cx| {
        app.sidebar = true;
        cx.notify();
    });
    assert!(!linked(&mut stage));
}

/// The trace lists a call that is opened from the conversation, whatever was
/// hidden there before.
#[test]
fn a_call_opened_in_the_trace_is_listed() {
    let (mut stage, _jobs) = Stage::alone();
    let call = stage.act(|app, _, _| {
        let trace = &app.timeline.trace;
        let mut calls = trace.records.iter().rev();
        calls.find_map(|record| record.call.clone()).unwrap()
    });
    let listed = |stage: &mut Stage| {
        let call = call.clone();
        stage.act(move |app, _, _| {
            let index = app.timeline.trace.records.iter();
            let index = index
                .enumerate()
                .find(|(_, record)| record.call.as_ref() == Some(&call));
            let index = index.unwrap().0;
            let mut entries = app.ledger.entries.iter();
            entries.any(|entry| matches!(entry, Entry::Record { index: i, .. } if *i == index))
        })
    };
    let hide: [fn(&mut Desktop, &mut Window, &mut Context<Desktop>); 4] = [
        |app, _, _| app.ledger.filter.hide_calls = true,
        |app, _, _| app.ledger.filter.hide_nested = true,
        |app, _, _| {
            let turns = app.timeline.turns.keys().copied();
            app.ledger.filter.folded = turns.collect();
        },
        |app, w, cx| {
            let query = app.ledger.query.clone();
            query.update(cx, |input, cx| input.set_value("no such text", w, cx));
            app.ledger.filter.query = "no such text".into();
        },
    ];
    for (i, hide) in hide.into_iter().enumerate() {
        stage.act(|app, w, cx| {
            app.panel(crate::Panel::Trace, cx);
            hide(app, w, cx);
        });
        stage.shows("");
        assert!(i == 1 || !listed(&mut stage), "{i}: it should be hidden");
        let open = call.clone();
        stage.act(|app, w, cx| {
            app.panel(crate::Panel::Chat, cx);
            app.show_in_trace(&open, w, cx);
        });
        assert!(listed(&mut stage), "{i}");
        let query = stage.act(|app, _, cx| app.ledger.query.read(cx).value().to_string());
        let filter = stage.act(|app, _, _| app.ledger.filter.query.clone());
        assert_eq!(query, filter, "the field shows another search");
    }
}

/// A line of any length can be read to its end somewhere.
#[test]
fn long_lines_open_as_text() {
    let (mut stage, _jobs) = Stage::alone();
    let output = format!("{}end", "x".repeat(9000));
    let call = json!({"turn":90,"step":1,"callId":"long","name":"bash","arguments":"{\"command\":\"cat a\"}"});
    let result = json!({"turn":90,"step":1,"message":{"toolCallId":"long",
        "content":[{"type":"text","text":output}]}});
    stage.tell(record(900_001, "tool/call", call));
    stage.tell(record(900_002, "tool/result", result));
    stage.act(|app, _, cx| {
        app.toggle_call(&"long".into(), cx);
        app.list.scroll_to_end();
    });
    let read = |stage: &mut Stage, button: &str| {
        stage.click(button);
        let text = stage.act(|app, _, _| app.detail.as_ref().unwrap().text.clone());
        assert!(text.contains("cat a") && text.ends_with("xend"));
    };
    read(&mut stage, "all-long");
    stage.act(|app, w, cx| app.show_in_trace(&"long".into(), w, cx));
    read(&mut stage, "whole-record");
}

/// What a progress bar drew over is not copied, also when the call failed.
#[test]
fn an_output_is_copied_as_it_is_shown() {
    for failed in [false, true] {
        let (mut stage, _jobs) = Stage::alone();
        let call = json!({"turn":90,"step":1,"callId":"a","name":"x","arguments":"{}"});
        let result = json!({"turn":90,"step":1,"message":{"toolCallId":"a","isError":failed,
            "content":[{"type":"text","text":"first\rsecond"}]}});
        stage.tell(record(900_001, "tool/call", call));
        stage.tell(record(900_002, "tool/result", result));
        stage.act(|app, w, cx| app.show_in_trace(&"a".into(), w, cx));
        stage.click("tab-output");
        stage.click("copy-record");
        let copied = stage.act(|_, _, cx| cx.read_from_clipboard().unwrap().text().unwrap());
        assert_eq!(copied, "second", "failed: {failed}");
    }
}

/// The text of a message can be copied, whatever follows it.
#[test]
fn a_message_with_a_picture_can_be_copied() {
    let picture = json!({"type":"image","attachment":{"attachmentId":"a","width":9,"height":9}});
    let send = |stage: &mut Stage, content: Value| {
        let message = json!({"content":content,"source":{"kind":"user"}});
        stage.tell(record(900_001, "user/message", message));
        stage.act(|app, _, _| app.list.scroll_to_end());
    };
    let (mut stage, _jobs) = Stage::alone();
    send(&mut stage, json!([{"type":"text","text":"看图"}, picture]));
    stage.click("copy-message");
    let copied = stage.act(|_, _, cx| cx.read_from_clipboard().unwrap().text().unwrap());
    assert_eq!(copied, "看图");
    let (mut stage, _jobs) = Stage::alone();
    send(&mut stage, json!([picture]));
    assert!(!stage.shows("copy-message"), "there is no text");
}

/// The overview shows every record, so each of them can be opened.
#[test]
fn a_hidden_record_is_listed_from_the_overview() {
    let (mut stage, _jobs) = Stage::alone();
    stage.act(|app, _, cx| {
        app.panel(crate::Panel::Trace, cx);
        let turns = app.timeline.turns.keys().copied();
        app.ledger.filter.folded = turns.collect();
    });
    assert!(!stage.shows("trace-record"));
    stage.click("trace-overview");
    assert!(stage.shows("trace-record"));
    let folded = stage.act(|app, _, _| (app.ledger.filter.folded.len(), app.timeline.turns.len()));
    assert_eq!(folded.0 + 1, folded.1, "the others stay as they are");
}

/// Settings of one plugin, as the Harness describes them.
fn settings(revision: u64, value: Value) -> Value {
    json!({"ns":"demo","revision":revision,"writable":true,"enabled":null,
    "value":value,"base":{},"user":value,
    "secrets":[{"path":["servers","a","token"],"set":true}],
    "schema":{"uid":1,"refs":{
        "1":{"type":"object","dict":{"size":2,"tags":3,"prompt":5,"servers":6}},
        "2":{"type":"number","meta":{}},"3":{"type":"array","inner":4},
        "4":{"type":"string","meta":{}},"5":{"type":"string","meta":{}},
        "6":{"type":"dict","inner":7},
        "7":{"type":"object","dict":{"url":4,"token":8}},
        "8":{"type":"string","meta":{"role":"secret"}}
    }}})
}
fn first() -> Value {
    json!({"size":1,"tags":["a"],"prompt":"一\n二","servers":{"a":{"url":"x"}}})
}
fn open_settings(stage: &mut Stage, view: Value) {
    stage.act(|app, w, cx| {
        app.panel(crate::Panel::Settings, cx);
        app.settings = vec![view];
        app.open_form("demo", w, cx);
    });
}
fn describe(stage: &mut Stage, view: Value) {
    let all = json!({"namespaces":[view]});
    stage.tell(Update::Response("settings/describe", 0, Ok(all)));
}
/// Replace the text of a field, as a user would.
fn retype(stage: &mut Stage, field: &str, text: &str) {
    select(stage, field);
    stage.write(text);
}
/// The same with text from somewhere else, which arrives at once.
fn paste(stage: &mut Stage, field: &str, text: &str) {
    let text = gpui::ClipboardItem::new_string(text.into());
    stage.act(|_, _, cx| cx.write_to_clipboard(text));
    select(stage, field);
    stage.key(if cfg!(target_os = "macos") {
        "cmd-v"
    } else {
        "ctrl-v"
    });
}
fn select(stage: &mut Stage, field: &str) {
    stage.click(field);
    stage.key(if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    });
}
/// The change that was sent since the last call. Nothing sends two.
fn saved(jobs: &Receiver<Job>) -> Option<Value> {
    let mut sent = requests(jobs);
    sent.retain(|(method, _)| *method == "settings/mutate");
    assert!(sent.len() < 2, "{sent:?}");
    sent.pop().map(|(_, args)| args)
}
fn save_failed(stage: &mut Stage, why: &'static str) {
    let refused = Err(anyhow::anyhow!("settings/mutate · {why}"));
    stage.tell(Update::Long("demo".into(), "settings/mutate", refused));
}
/// Save after someone else did, and return what was sent. Until the user saves
/// again, [`saved`] has to find nothing.
fn conflict(stage: &mut Stage, jobs: &Receiver<Job>) -> Value {
    stage.click("save-form");
    let sent = saved(jobs).unwrap();
    save_failed(stage, "revision conflict");
    sent
}
/// Text on screen in a field.
fn shown(stage: &mut Stage, field: &str) -> String {
    stage.act(|app, _, cx| app.form.as_ref().unwrap().editor_text(field, cx).0)
}

/// Settings are read and saved by different threads. What was read before a
/// save can arrive after it.
#[test]
fn a_confirmed_save_outlasts_an_older_list() {
    let (mut stage, _jobs) = Stage::alone();
    let size = |size: u64| {
        let mut value = first();
        value["size"] = json!(size);
        value
    };
    let list = |stage: &mut Stage, other: u64, view: Value| {
        let all = json!({"namespaces":[{"ns":"other","revision":other},view]});
        stage.tell(Update::Response("settings/describe", 0, Ok(all)));
        // The rest of the list is always news.
        let known = stage.act(|app, _, _| app.settings[0]["revision"].clone());
        assert_eq!(known, other);
        shown(stage, "size")
    };
    let save = |stage: &mut Stage, value: u64, revision: u64| {
        retype(stage, "field-size", &value.to_string());
        stage.click("save-form");
        let done = Ok(settings(revision, size(value)));
        stage.tell(Update::Long("demo".into(), "settings/mutate", done));
        assert_eq!(shown(stage, "size"), value.to_string());
    };
    open_settings(&mut stage, settings(4, first()));
    save(&mut stage, 2, 5);
    assert_eq!(list(&mut stage, 9, settings(4, size(1))), "2");
    assert_eq!(list(&mut stage, 9, settings(6, size(3))), "3");
    // The first list can also be newer.
    save(&mut stage, 4, 7);
    assert_eq!(list(&mut stage, 9, settings(8, size(5))), "5");
    // Lists are read one by one, so that the second one is not older, even if
    // its numbers start again.
    save(&mut stage, 6, 9);
    assert_eq!(list(&mut stage, 9, settings(8, size(5))), "6");
    assert_eq!(list(&mut stage, 0, settings(0, size(7))), "7");
    // So do those of another Harness.
    save(&mut stage, 8, 1);
    reconnect(&mut stage);
    assert_eq!(list(&mut stage, 0, settings(0, size(9))), "9");
}

/// A list changed elsewhere is shown before it can be edited again.
#[test]
fn a_conflict_shows_the_latest_value_of_every_field() {
    let (mut stage, jobs) = Stage::alone();
    open_settings(&mut stage, settings(4, first()));
    retype(&mut stage, "field-size", "2");
    assert_eq!(conflict(&mut stage, &jobs)["expectedRevision"], 4);
    let mut latest = first();
    latest["tags"] = json!(["a", "b"]);
    describe(&mut stage, settings(5, latest));
    assert_eq!(shown(&mut stage, "tags"), json!(["a", "b"]).pretty());
    assert_eq!(shown(&mut stage, "size"), "2", "the edit is kept");
    stage.click_again("save-form");
    assert_eq!(
        saved(&jobs),
        None,
        "only the user saves it, and reads it first"
    );
    stage.click("save-form");
    assert_eq!(saved(&jobs).unwrap()["expectedRevision"], 5);
}

/// The button can be pressed before that, and released after it.
#[test]
fn a_save_from_before_a_conflict_replaces_nothing() {
    for refused in [false, true] {
        let (mut stage, jobs) = Stage::alone();
        open_settings(&mut stage, settings(4, first()));
        retype(&mut stage, "field-size", "2");
        let at = stage.place("save-form").center();
        stage.click_at(at);
        assert!(saved(&jobs).is_some());
        // Either the save still runs, or the latest values are still read.
        if refused {
            save_failed(&mut stage, "revision conflict");
        }
        stage.press_at(at);
        if !refused {
            save_failed(&mut stage, "revision conflict");
        }
        let mut theirs = first();
        theirs["size"] = json!(3);
        describe(&mut stage, settings(5, theirs));
        assert!(stage.shows("elsewhere-size"));
        stage.release_at(at);
        assert_eq!(saved(&jobs), None, "{refused}");
        stage.click_at(at);
        assert_eq!(saved(&jobs).unwrap()["expectedRevision"], 5);
    }
    // The click can also come before the latest values are drawn.
    let (mut stage, jobs) = Stage::alone();
    open_settings(&mut stage, settings(4, first()));
    retype(&mut stage, "field-size", "2");
    conflict(&mut stage, &jobs);
    let at = stage.place("save-form").center();
    let mut theirs = first();
    theirs["size"] = json!(3);
    let list = json!({"namespaces":[settings(5, theirs)]});
    stage.early_click_at(at, |app, w, cx| {
        app.apply(Update::Response("settings/describe", 0, Ok(list)), w, cx);
    });
    assert_eq!(saved(&jobs), None);
    assert!(stage.shows("elsewhere-size"));
    stage.click_at(at);
    assert_eq!(saved(&jobs).unwrap()["expectedRevision"], 5);
}

/// What cannot be merged is shown, before a save replaces it.
#[test]
fn a_change_made_elsewhere_is_shown_before_it_is_replaced() {
    let mut old = first();
    old["servers"] = json!({"a":{"url":"x","args":["one","two"]},"b":{"url":"x"}});
    let args = "/servers/a/args";
    for (field, place, mine, theirs, note) in [
        ("size", "/size", json!(2), json!(3), "改为 3"),
        ("prompt", "/prompt", json!("我"), json!("他"), "改为 他"),
        (
            "tags",
            "/tags",
            json!(["mine"]),
            json!(["a", "b"]),
            r#"改为 ["a","b"]"#,
        ),
        (
            "servers",
            args,
            json!(["mine", "two"]),
            json!(["one", "b"]),
            r#"把 a.args 改为 ["one","b"]"#,
        ),
        (
            "servers",
            args,
            json!(["mine"]),
            Value::Null,
            "删除了 a.args",
        ),
        (
            "servers",
            "/servers/b",
            Value::Null,
            json!({"url":"y"}),
            r#"把 b 改为 {"url":"y"}"#,
        ),
    ] {
        let with = |value: &Value| {
            let mut all = old.clone();
            if value.is_null() {
                let (map, key) = place.rsplit_once('/').unwrap();
                let map = all.pointer_mut(map).unwrap().as_object_mut().unwrap();
                map.remove(key);
            } else {
                *all.pointer_mut(place).unwrap() = value.clone();
            }
            all
        };
        let text = |all: &Value| match &all[field] {
            Value::String(text) => text.clone(),
            value => value.to_string(),
        };
        let (mut stage, jobs) = Stage::alone();
        open_settings(&mut stage, settings(4, old.clone()));
        retype(&mut stage, &format!("field-{field}"), &text(&with(&mine)));
        let sent = conflict(&mut stage, &jobs);
        assert_eq!(sent["expectedRevision"], 4);
        let note = format!("text 别处{note}");
        assert!(!stage.shows(&note));
        describe(&mut stage, settings(5, with(&theirs)));
        assert!(stage.shows(&note), "{note}");
        assert_eq!(saved(&jobs), None, "only the user saves it");
        // The user has seen it, and saves the same again.
        let again = conflict(&mut stage, &jobs);
        assert_eq!(again["expectedRevision"], 5);
        assert_eq!(again["ops"], sent["ops"]);
        // It stays while both differ, also after another change elsewhere.
        let mut later = with(&theirs);
        later["size"] = json!(if field == "size" { 3 } else { 9 });
        describe(&mut stage, settings(6, later.clone()));
        assert!(stage.shows(&note), "{note}");
        assert_eq!(saved(&jobs), None, "only the user saves it");
        retype(&mut stage, &format!("field-{field}"), &text(&later));
        assert!(!stage.shows(&note), "both are the same now");
        // From here on, an edit is a new one.
        retype(&mut stage, &format!("field-{field}"), &text(&with(&mine)));
        assert!(!stage.shows(&note));
    }
}

/// A change that was made after a save can be known before its reply comes.
#[test]
fn the_reply_to_a_save_does_not_bring_back_older_settings() {
    let (mut stage, jobs) = Stage::alone();
    let with = |size: u64| {
        let mut all = first();
        all["size"] = json!(size);
        all
    };
    let message = |app: &Desktop| app.form.as_ref().unwrap().message.clone();
    let save = |stage: &mut Stage, size: &str| {
        retype(stage, "field-size", size);
        stage.click("save-form");
        assert!(saved(&jobs).is_some());
    };
    let replied = |stage: &mut Stage, view: Value| {
        stage.tell(Update::Long("demo".into(), "settings/mutate", Ok(view)));
    };
    open_settings(&mut stage, settings(4, first()));
    save(&mut stage, "2");
    describe(&mut stage, settings(6, with(3)));
    replied(&mut stage, settings(5, with(2)));
    assert_eq!(shown(&mut stage, "size"), "3");
    let text = stage.act(|app, _, _| message(app));
    assert!(text.contains("别处"), "{text}");
    save(&mut stage, "4");
    replied(&mut stage, settings(7, with(4)));
    assert_eq!(shown(&mut stage, "size"), "4");
    assert_eq!(stage.act(|app, _, _| message(app)), "已保存");
}

/// Each place is settled on its own, and a long value is not shown in full.
#[test]
fn a_change_made_elsewhere_can_be_taken_over() {
    let (mut stage, _jobs) = Stage::alone();
    let servers = |a: &str, b: &str| json!({"a":{"url":a},"b":{"url":b}});
    let with = |servers: Value| {
        let mut all = first();
        all["servers"] = servers;
        all
    };
    open_settings(&mut stage, settings(4, with(servers("x", "x"))));
    let mine = servers("mine", "mine").to_string();
    retype(&mut stage, "field-servers", &mine);
    stage.click("save-form");
    save_failed(&mut stage, "revision conflict");
    let long = "他".repeat(900);
    describe(&mut stage, settings(5, with(servers("theirs", &long))));
    let notes = |stage: &mut Stage| {
        let (a, b) = ("text 别处把 a.url 改为 theirs", "text 别处把 b.url 改为 ");
        (
            stage.shows(a),
            stage.shows(&format!("{b}{}…", "他".repeat(666))),
        )
    };
    assert_eq!(notes(&mut stage), (true, true));
    let both = servers("theirs", "mine").to_string();
    retype(&mut stage, "field-servers", &both);
    assert_eq!(notes(&mut stage), (false, true));
    // What is not complete yet settles nothing.
    retype(&mut stage, "field-servers", "{");
    assert_eq!(notes(&mut stage), (true, true));
}

/// Settings that are one secret, and whether it is stored.
fn secret(revision: u64, set: bool) -> Value {
    let mut view = settings(revision, json!({}));
    view["secrets"] = json!([{"path":["key"],"set":set}]);
    view["schema"] = json!({"uid":1,"refs":{
        "1":{"type":"object","dict":{"key":2}},"2":{"type":"string","meta":{"role":"secret"}}
    }});
    view
}

/// What can be told about a secret that was changed elsewhere.
const SECRET_NOTES: [&str; 3] = [
    "现在已设置，之前没有",
    "现在没有设置，之前有",
    "可能在别处换过，无法判断",
];

/// The Harness only says whether a secret is stored. Before a save replaces
/// it, the page tells as much as that tells.
#[test]
fn a_secret_changed_elsewhere_is_reported() {
    for (states, note) in [
        (&[false, true][..], Some(0)),
        (&[true, false], Some(1)),
        (&[true, true], Some(2)),
        (&[false, false], None),
        // What counts is how it was when the edit was made.
        (&[false, true, true], Some(0)),
        (&[false, true, false], None),
        (&[true, false, true], Some(2)),
    ] {
        let (mut stage, jobs) = Stage::alone();
        let hint = |stage: &mut Stage| {
            stage.act(|app, _, cx| app.form.as_ref().unwrap().editor_text("key", cx).1)
        };
        let notes = |stage: &mut Stage| {
            let notes = SECRET_NOTES.map(|note| stage.shows(&format!("text 这个密钥{note}")));
            let count = notes.iter().filter(|shown| **shown).count();
            assert_eq!(count, usize::from(stage.shows("elsewhere-key")));
            notes.iter().position(|shown| *shown)
        };
        open_settings(&mut stage, secret(4, states[0]));
        retype(&mut stage, "field-key", "mine");
        for (revision, now) in (5..).zip(&states[1..]) {
            stage.click("save-form");
            assert_eq!(saved(&jobs).unwrap()["expectedRevision"], revision - 1);
            save_failed(&mut stage, "revision conflict");
            describe(&mut stage, secret(revision, *now));
            assert_eq!(hint(&mut stage).contains("已配置"), *now);
        }
        assert_eq!(notes(&mut stage), note, "{states:?}");
        assert_eq!(shown(&mut stage, "key"), "mine");
        assert_eq!(saved(&jobs), None, "only the user saves it");
        stage.click("save-form");
        let set = json!([{"op":"set","path":["key"],"value":"mine"}]);
        assert_eq!(saved(&jobs).unwrap()["ops"], set);
        save_failed(&mut stage, "key is too short");
        // Without the edit, the stored one stays. Another edit is a new one.
        for text in [" ", "next"] {
            retype(&mut stage, "field-key", text);
            assert_eq!(notes(&mut stage), None);
        }
    }
}

/// The text of a map does not show its secrets either. They are only told
/// about if the edit writes or deletes them.
#[test]
fn a_secret_in_a_map_changed_elsewhere_is_reported() {
    let servers = json!({"a":{"url":"x"},"b":{"url":"x"}});
    let view = |revision: u64, set: [bool; 2]| {
        let mut value = first();
        value["servers"] = servers.clone();
        let mut view = settings(revision, value);
        // A place can be left out when nothing is stored there.
        let set = ["a", "b"].into_iter().zip(set).filter(|(_, set)| *set);
        let slot = |(name, _)| json!({"path":["servers",name,"token"],"set":true});
        view["secrets"] = set.map(slot).collect();
        view
    };
    let (set, cleared, unsure) = (0, 1, 2);
    let write = json!({"a":{"url":"x","token":"mine"},"b":{"url":"x"}});
    let (rename, delete) = (
        json!({"a":{"url":"y"},"b":{"url":"x"}}),
        json!({"a":{"url":"x"}}),
    );
    // Some settings take an address in place of an entry, or of all of them.
    let (address, list) = (
        json!({"a":{"url":"x"},"b":"x"}),
        json!({"a":{"url":"x"},"b":["x"]}),
    );
    for (edit, before, now, expected) in [
        (Some(&write), [false, true], [true, true], vec![("a", set)]),
        (
            Some(&write),
            [true, false],
            [false, true],
            vec![("a", cleared)],
        ),
        (
            Some(&write),
            [true, true],
            [true, false],
            vec![("a", unsure)],
        ),
        (Some(&rename), [true, false], [true, true], vec![]),
        (Some(&delete), [true, false], [true, true], vec![("b", set)]),
        (
            Some(&delete),
            [true, true],
            [false, true],
            vec![("b", unsure)],
        ),
        (Some(&delete), [false, true], [true, false], vec![]),
        (
            Some(&address),
            [true, false],
            [true, true],
            vec![("b", set)],
        ),
        (Some(&address), [true, true], [true, false], vec![]),
        (Some(&list), [true, true], [true, true], vec![("b", unsure)]),
        (
            Some(&json!("x")),
            [false, true],
            [true, true],
            vec![("a", set), ("b", unsure)],
        ),
        // The default has no secrets.
        (None, [true, false], [true, false], vec![("a", unsure)]),
        (None, [true, false], [false, true], vec![("b", set)]),
    ] {
        let (mut stage, _jobs) = Stage::alone();
        let notes = |stage: &mut Stage| {
            let mut all = Vec::new();
            for name in ["a", "b"] {
                let text = |note: &str| format!("text 密钥 {name}.token {note}");
                let shown = SECRET_NOTES.map(|note| stage.shows(&text(note)));
                let shown = shown.into_iter().enumerate().filter(|(_, shown)| *shown);
                all.extend(shown.map(|(note, _)| (name, note)));
            }
            all
        };
        open_settings(&mut stage, view(4, before));
        match edit {
            Some(edit) => paste(&mut stage, "field-servers", &edit.to_string()),
            None => stage.click("reset-servers"),
        }
        stage.click("save-form");
        save_failed(&mut stage, "revision conflict");
        describe(&mut stage, view(5, now));
        assert_eq!(notes(&mut stage), expected, "{edit:?} {before:?} {now:?}");
    }
    // Nobody knows yet what this is going to be.
    let (mut stage, _jobs) = Stage::alone();
    open_settings(&mut stage, view(4, [false, false]));
    paste(&mut stage, "field-servers", &rename.to_string());
    stage.click("save-form");
    save_failed(&mut stage, "revision conflict");
    describe(&mut stage, view(5, [false, true]));
    let note = format!("text 密钥 b.token {}", SECRET_NOTES[0]);
    assert!(!stage.shows(&note));
    retype(&mut stage, "field-servers", "{");
    assert!(stage.shows(&note));
}

/// Spaces cannot be seen in the field of a secret, and must not delete it.
#[test]
fn an_empty_secret_stays_as_it_is() {
    let (mut stage, jobs) = Stage::alone();
    let mut view = secret(4, true);
    view["user"] = json!({"key":null});
    open_settings(&mut stage, view);
    retype(&mut stage, "field-key", "  ");
    stage.click("save-form");
    assert_eq!(saved(&jobs), None);
    retype(&mut stage, "field-key", " new ");
    stage.click("save-form");
    let set = json!([{"op":"set","path":["key"],"value":"new"}]);
    assert_eq!(saved(&jobs).unwrap()["ops"], set);
}

/// Going back to the default can undo a change as well.
#[test]
fn a_default_does_not_silently_undo_a_change() {
    let (mut stage, _jobs) = Stage::alone();
    open_settings(&mut stage, settings(4, first()));
    stage.click("reset-size");
    stage.click("save-form");
    save_failed(&mut stage, "revision conflict");
    let mut latest = first();
    latest["size"] = json!(3);
    describe(&mut stage, settings(5, latest));
    assert!(stage.shows("text 别处改为 3"));
}

/// Two clients that edit different entries of a map both keep their change.
#[test]
fn edits_from_both_sides_are_merged() {
    let (mut stage, jobs) = Stage::alone();
    let mut value = first();
    value["servers"] = json!({"a":{"url":"x"},"b":{"url":"x"},"c":{"url":"x"}});
    open_settings(&mut stage, settings(4, value.clone()));
    let mine = json!({"a":{"url":"mine"},"b":{"url":"x"},"c":{"url":"x"}});
    retype(&mut stage, "field-servers", &mine.to_string());
    conflict(&mut stage, &jobs);
    value["servers"] = json!({"a":{"url":"x"},"b":{"url":"theirs"},"d":{"url":"theirs"}});
    describe(&mut stage, settings(5, value));
    let both = json!({"a":{"url":"mine"},"b":{"url":"theirs"},"d":{"url":"theirs"}});
    assert_eq!(shown(&mut stage, "servers"), both.pretty());
    assert_eq!(saved(&jobs), None);
    stage.click("save-form");
    let sent = saved(&jobs).unwrap();
    assert_eq!(sent["expectedRevision"], 5);
    assert_eq!(
        sent["ops"],
        json!([{"op":"set","path":["servers","a","url"],"value":"mine"}])
    );
}

/// Two clients can also add the same entry, each with other fields.
#[test]
fn an_entry_added_on_both_sides_is_merged() {
    let (mut stage, jobs) = Stage::alone();
    open_settings(&mut stage, settings(4, first()));
    let mine = json!({"a":{"url":"x"},"new":{"url":"mine"}});
    retype(&mut stage, "field-servers", &mine.to_string());
    conflict(&mut stage, &jobs);
    let mut value = first();
    value["servers"]["new"] = json!({"about":"theirs"});
    describe(&mut stage, settings(5, value));
    assert_eq!(saved(&jobs), None);
    stage.click("save-form");
    assert_eq!(
        saved(&jobs).unwrap()["ops"],
        json!([{"op":"set","path":["servers","new","url"],"value":"mine"}])
    );
}

/// The latest values can arrive while a map is only half written. What it
/// lacks then was not removed by the user.
#[test]
fn a_half_written_map_does_not_undo_changes_elsewhere() {
    let (mut stage, jobs) = Stage::alone();
    open_settings(&mut stage, settings(4, first()));
    retype(&mut stage, "field-size", "2");
    conflict(&mut stage, &jobs);
    let written = json!({"a":{"url":"x"},"mine":{"url":"y"}}).to_string();
    retype(
        &mut stage,
        "field-servers",
        written.strip_suffix('}').unwrap(),
    );
    let mut value = first();
    value["servers"]["theirs"] = json!({"url":"z"});
    describe(&mut stage, settings(5, value.clone()));
    stage.write("}");
    assert_eq!(saved(&jobs), None);
    // The Harness refuses the old revision, and the edits are merged.
    assert_eq!(conflict(&mut stage, &jobs)["expectedRevision"], 4);
    describe(&mut stage, settings(5, value));
    assert_eq!(saved(&jobs), None);
    stage.click("save-form");
    let sent = saved(&jobs).unwrap();
    assert_eq!(sent["expectedRevision"], 5);
    assert_eq!(
        sent["ops"],
        json!([
            {"op":"set","path":["servers","mine"],"value":{"url":"y"}},
            {"op":"set","path":["size"],"value":2},
        ])
    );
}

/// What is typed while a save runs is neither lost nor called saved.
#[test]
fn a_form_is_locked_while_it_is_saved() {
    let (mut stage, jobs) = Stage::alone();
    open_settings(&mut stage, settings(4, first()));
    retype(&mut stage, "field-size", "2");
    stage.click("save-form");
    assert!(saved(&jobs).is_some());
    for field in ["size", "prompt", "servers"] {
        let before = shown(&mut stage, field);
        retype(&mut stage, &format!("field-{field}"), "7");
        assert_eq!(
            shown(&mut stage, field),
            before,
            "this edit would vanish with the reply"
        );
    }
}

/// Leaving a page does not throw away what was typed there.
#[test]
fn unsaved_settings_wait_until_the_page_is_opened_again() {
    let (mut stage, jobs) = Stage::alone();
    let reopen = |stage: &mut Stage| {
        stage.act(|app, w, cx| {
            app.panel(crate::Panel::Settings, cx);
            app.open_form("demo", w, cx);
        });
    };
    open_settings(&mut stage, settings(4, first()));
    retype(&mut stage, "field-size", "2");
    stage.act(|app, _, cx| app.panel(crate::Panel::Chat, cx));
    reopen(&mut stage);
    assert_eq!(shown(&mut stage, "size"), "2");
    // A save can also fail after the page was left.
    stage.click("save-form");
    assert!(saved(&jobs).is_some());
    stage.click("back-to-settings");
    save_failed(&mut stage, "size is too small");
    let error = stage.act(|app, _, _| app.error.clone());
    assert!(error.contains("没有保存") && error.contains("too small"));
    reopen(&mut stage);
    assert_eq!(shown(&mut stage, "size"), "2");
    stage.click("save-form");
    assert!(saved(&jobs).is_some(), "the page is stuck in saving");
    // And it can succeed, without a word about it on another page.
    stage.click("back-to-settings");
    let mut value = first();
    value["size"] = json!(2);
    let reply = Update::Long("demo".into(), "settings/mutate", Ok(settings(5, value)));
    stage.tell(reply);
    reopen(&mut stage);
    assert_eq!(shown(&mut stage, "size"), "2");
    stage.click("save-form");
    assert!(saved(&jobs).is_none(), "nothing is left to save");
}

/// A new connection reads everything again, except what the user wrote.
#[test]
fn unsaved_settings_survive_a_reconnect() {
    let (mut stage, _jobs) = Stage::alone();
    stage.act(|app, _, _| app.url = "http://127.0.0.1:1/?token=a".into());
    open_settings(&mut stage, settings(4, first()));
    retype(&mut stage, "field-size", "2");
    stage.click("save-form");
    let (jobs, requests) = std::sync::mpsc::channel();
    stage.act(|app, _, cx| app.offline("测试".into(), cx));
    stage.click("save-form");
    let message = |stage: &mut Stage| {
        let form = stage.act(|app, _, _| app.form.as_ref().unwrap().message.clone());
        form.to_string()
    };
    assert!(message(&mut stage).contains("未连接"), "it cannot be saved");
    stage.act(|app, _, _| app.jobs = Some(jobs));
    stage.tell(Update::Ready("http://127.0.0.1:1/?token=b".into()));
    stage.act(|app, _, _| app.client = "window".into());
    describe(&mut stage, settings(4, first()));
    assert!(stage.shows("save-form"), "the page was closed");
    assert!(message(&mut stage).contains("没有保存"));
    stage.click("save-form");
    let sent = saved(&requests).expect("the save is stuck, or the edit is gone");
    assert_eq!(sent["ops"][0]["value"], 2);
    // The Harness did save, but the connection was lost before it could say
    // so. Only settings from the new connection can tell.
    let jobs = stage.act(|app, _, cx| {
        let jobs = app.jobs.clone();
        app.offline("测试".into(), cx);
        jobs
    });
    stage.act(|app, _, _| app.jobs = jobs);
    stage.tell(Update::Ready("http://127.0.0.1:1/?token=c".into()));
    assert!(message(&mut stage).contains("不确定"));
    let mut value = first();
    value["size"] = json!(2);
    describe(&mut stage, settings(5, value));
    assert_eq!(message(&mut stage), "已保存");
}

/// The client never sees a secret, so it must not write around one.
#[test]
fn only_changed_parts_of_a_map_are_sent() {
    let (mut stage, jobs) = Stage::alone();
    open_settings(&mut stage, settings(4, first()));
    let edited = json!({"a":{"url":"y"},"b":{"url":"z"}});
    retype(&mut stage, "field-servers", &edited.to_string());
    stage.click("save-form");
    assert_eq!(
        saved(&jobs).unwrap()["ops"],
        json!([
            {"op":"set","path":["servers","a","url"],"value":"y"},
            {"op":"set","path":["servers","b"],"value":{"url":"z"}},
        ])
    );
}

/// A prompt keeps its lines.
#[test]
fn text_with_lines_keeps_them() {
    let (mut stage, jobs) = Stage::alone();
    open_settings(&mut stage, settings(4, first()));
    stage.click("field-prompt");
    stage.key(if cfg!(target_os = "macos") {
        "cmd-down"
    } else {
        "ctrl-end"
    });
    stage.write("!");
    stage.click("save-form");
    let sent = saved(&jobs).unwrap();
    assert_eq!(sent["ops"][0]["value"], "一\n二!");
    // Also those at its ends, which are on screen as well.
    let (mut stage, jobs) = Stage::alone();
    let mut value = first();
    value["prompt"] = json!("  first\nsecond\n\n");
    open_settings(&mut stage, settings(4, value));
    stage.click("field-prompt");
    stage.key(if cfg!(target_os = "macos") {
        "cmd-down"
    } else {
        "ctrl-end"
    });
    stage.write("!");
    stage.click("save-form");
    let sent = saved(&jobs).unwrap();
    assert_eq!(sent["ops"][0]["value"], "  first\nsecond\n\n!");
}

/// A reply settles the command that it answers, whatever else was sent or
/// attached in the meantime.
#[test]
fn a_command_only_uses_up_what_was_sent_with_it() {
    let (mut stage, jobs) = Stage::alone();
    let list = json!([{"name":"compact"},{"name":"plan","input":{"attachments":true}}]);
    stage.tell(Update::Response("commands/list", 0, Ok(list)));
    let send = |stage: &mut Stage, text: &'static str| {
        stage.act(|app, w, cx| {
            app.composer
                .update(cx, |input, cx| input.set_value(text, w, cx));
            app.send(w, cx);
        });
        let sent = jobs.try_iter().find_map(|job| match job {
            Job::Long(id, "commands/execute", ..) => Some(id),
            _ => None,
        });
        sent.expect("the command was not sent")
    };
    let attach = |stage: &mut Stage, name: &str| {
        stage.act(|app, _, _| {
            app.attachment = Some(Attached::read(name.into()));
        });
    };
    let state = |stage: &mut Stage| {
        stage.act(|app, _, cx| {
            let file = app.attachment.as_ref();
            (
                app.composer.read(cx).value().to_string(),
                file.map(|file| file.path.display().to_string()),
                app.blocked(),
            )
        })
    };
    let done = |stage: &mut Stage, id: &str, result| {
        stage.tell(Update::Long(id.into(), "commands/execute", result));
    };
    let success = || Ok(json!({"result":{"kind":"success"}}));
    let failure = || Ok(json!({"result":{"kind":"error","text":"refused"}}));
    let cancelled = || Ok(json!({"result":{"kind":"error","text":"cancelled"}}));
    let problem = |stage: &mut Stage| stage.act(|app, _, _| std::mem::take(&mut app.error));
    // Compacting takes minutes and leaves the composer free.
    let compact = send(&mut stage, "/compact");
    attach(&mut stage, "a.txt");
    let plan = send(&mut stage, "/plan first");
    let pending = ("/plan first".to_owned(), Some("a.txt".to_owned()), true);
    assert_eq!(state(&mut stage), pending);
    done(&mut stage, &compact, success());
    assert_eq!(state(&mut stage), pending, "another command ended");
    done(&mut stage, &plan, Err(anyhow::anyhow!("timeout")));
    let kept = (pending.0, pending.1, false);
    assert_eq!(state(&mut stage), kept);
    assert!(problem(&mut stage).contains("timeout"));
    let plan = send(&mut stage, "/plan first");
    done(&mut stage, &plan, failure());
    assert_eq!(state(&mut stage), kept);
    assert_eq!(problem(&mut stage), "refused");
    // Also a file that was chosen a second time is another attachment.
    for (text, name) in [("/plan second", "b.txt"), ("/plan third", "b.txt")] {
        let plan = send(&mut stage, text);
        attach(&mut stage, name);
        done(&mut stage, &plan, success());
        assert_eq!(
            state(&mut stage),
            (String::new(), Some("b.txt".into()), false),
            "this file was not sent"
        );
    }
    // Without a file, a line that was refused can be corrected as well. The
    // reason stays beside it when another command fails.
    stage.act(|app, _, _| app.attachment = None);
    let compact = send(&mut stage, "/compact");
    let plan = send(&mut stage, "/plan fourth");
    done(&mut stage, &plan, failure());
    done(&mut stage, &compact, cancelled());
    assert_eq!(state(&mut stage), ("/plan fourth".into(), None, false));
    assert_eq!(problem(&mut stage), "refused");
    let plan = send(&mut stage, "/plan fifth");
    done(&mut stage, &plan, success());
    assert_eq!(state(&mut stage), (String::new(), None, false));
    assert_eq!(problem(&mut stage), "");
    // So can one that is refused while another session is open.
    let plan = send(&mut stage, "/plan sixth");
    stage.act(|app, w, cx| app.select("other".into(), w, cx));
    done(&mut stage, &plan, failure());
    assert_eq!(problem(&mut stage), "", "this is another session");
    stage.act(|app, w, cx| app.select("test".into(), w, cx));
    assert_eq!(state(&mut stage).0, "/plan sixth");
}

/// A plugin can add a command while the list is read. Its line must not
/// reach the model.
#[test]
fn a_line_waits_for_the_current_commands() {
    let (mut stage, jobs) = Stage::alone();
    // Since the last call: how often the list was asked for, and everything
    // that was sent to a session.
    let phase = || {
        let (mut reads, mut sent) = (0, Vec::new());
        for job in jobs.try_iter() {
            match job {
                Job::Call("commands/list", ..) => reads += 1,
                Job::Prompt(_, session, text, ..) => sent.push(("session/prompt", session, text)),
                Job::Long(_, method @ "commands/execute", args, _) => {
                    let text = |key: &str| args[key].as_str().unwrap().to_owned();
                    sent.push((method, text("agentId"), text("line")));
                }
                _ => (),
            }
        }
        (reads, sent)
    };
    let sent = |method, session: &str, text: &str| {
        let sent = (method, session.to_owned(), text.to_owned());
        (0, vec![sent])
    };
    let (reads, nothing) = ((1, vec![]), (0, vec![]));
    compose(&mut stage, "/new x");
    send(&mut stage);
    assert_eq!(phase(), reads);
    commands_changed(&mut stage);
    assert_eq!(phase(), nothing, "one is on its way");
    let before = json!([{"name":"compact"}]);
    stage.tell(Update::Response("commands/list", 0, Ok(before)));
    assert_eq!(phase(), reads, "the list is out of date");
    let now = || Ok(json!([{"name":"new","input":{}}]));
    stage.tell(Update::Response("commands/list", 0, now()));
    assert_eq!(phase(), sent("commands/execute", "test", "/new x"));
    // The line stays until it is done. The next list does not send it again.
    commands_changed(&mut stage);
    assert_eq!(phase(), reads);
    stage.tell(Update::Response("commands/list", 0, now()));
    assert_eq!(phase(), nothing);
    // Another session has its own.
    enter(&mut stage, "other");
    compose(&mut stage, "/new y");
    send(&mut stage);
    assert_eq!(phase(), reads);
    stage.tell(Update::Response("commands/list", 1, Ok(json!([]))));
    assert_eq!(phase(), nothing, "it can be a skill");
    skills(&mut stage, json!([]));
    assert_eq!(phase(), sent("session/prompt", "other", "/new y"));
}

/// The user can go on with the next message while a line waits.
#[test]
fn what_is_typed_after_a_waiting_line_stays() {
    let (mut stage, jobs) = Stage::alone();
    let write = |stage: &mut Stage, text: &'static str| {
        stage.act(|app, w, cx| {
            app.composer
                .update(cx, |input, cx| input.set_value(text, w, cx));
        });
    };
    let draft = |stage: &mut Stage| stage.act(|app, _, cx| app.composer.read(cx).value());
    let lines = || {
        let sent = executed(&jobs).into_iter();
        sent.map(|(_, _, line, _)| line).collect::<Vec<_>>()
    };
    for next in ["", "next", "/com"] {
        write(&mut stage, "/compact");
        stage.act(|app, w, cx| app.send(w, cx));
        if !next.is_empty() {
            write(&mut stage, next);
        }
        assert!(lines().is_empty(), "the list is still read");
        let list = json!([{"name":"compact"}]);
        stage.tell(Update::Response("commands/list", 0, Ok(list)));
        assert_eq!(lines(), ["/compact"]);
        assert_eq!(draft(&mut stage), next);
        stage.act(|app, _, cx| app.commands_changed(cx));
    }
    // If it cannot be sent, it is at least named.
    write(&mut stage, "/compact");
    stage.act(|app, w, cx| app.send(w, cx));
    write(&mut stage, "next");
    let failed = Err(anyhow::anyhow!("closed"));
    stage.tell(Update::Response("commands/list", 0, failed));
    assert!(stage.act(|app, _, _| app.error.contains("「/compact」")));
    assert_eq!(draft(&mut stage), "next");
    // A name that is picked from the menu leaves nothing behind.
    write(&mut stage, "/com");
    let list = json!([{"name":"compact"}]);
    stage.tell(Update::Response("commands/list", 0, Ok(list)));
    stage.act(|app, w, cx| app.composer.update(cx, |input, cx| input.focus(w, cx)));
    assert!(lines().is_empty());
    stage.key("enter");
    assert_eq!(lines(), ["/compact"]);
    assert_eq!(draft(&mut stage), "");
}

/// Text, file and error, as the user sees them.
fn composed(stage: &mut Stage) -> (String, String, String) {
    stage.act(|app, _, cx| {
        let file = app.attachment.as_ref().map(Attached::name);
        let text = app.composer.read(cx).value().to_string();
        (text, file.unwrap_or_default(), app.error.clone())
    })
}
fn compose(stage: &mut Stage, text: &str) {
    let text = text.to_owned();
    stage.act(|app, w, cx| {
        app.composer
            .update(cx, |input, cx| input.set_value(text, w, cx));
    });
}
/// Open a session and get its content.
fn enter(stage: &mut Stage, session: &str) {
    let epoch = stage.act(|app, w, cx| {
        app.select(session.into(), w, cx);
        app.epoch
    });
    let state = json!({"asOf":0});
    stage.tell(Update::Snapshot(epoch, Default::default(), state));
}
/// What is said about the draft that can be brought back.
fn hint(stage: &mut Stage) -> String {
    let hint = stage.act(|app, _, _| app.drafts.next(&app.session).unwrap().hint());
    assert!(stage.shows(&format!("text {hint}")));
    hint
}
/// Commands of the open session, all with room for a line.
fn commands(stage: &mut Stage) {
    let epoch = stage.act(|app, _, _| app.epoch);
    let list = json!([{"name":"compact"},{"name":"goal","input":{"attachments":true}},
        {"name":"note","input":{}}]);
    stage.tell(Update::Response("commands/list", epoch, Ok(list)));
}
/// Without them, nobody knows whether a name is that of a skill.
fn skills(stage: &mut Stage, list: Value) {
    let epoch = stage.act(|app, _, _| app.epoch);
    let list = Ok(json!({"skills":list}));
    stage.tell(Update::Response("skills/list", epoch, list));
}
/// Commands that were sent, as request, session, line and file.
fn executed(jobs: &Receiver<Job>) -> Vec<(String, String, String, String)> {
    jobs.try_iter()
        .filter_map(|job| match job {
            Job::Long(id, "commands/execute", args, file) => {
                let text = |key: &str| args[key].as_str().unwrap().to_owned();
                let file = file.map(|file| file.path.display().to_string());
                Some((id, text("agentId"), text("line"), file.unwrap_or_default()))
            }
            Job::Prompt(..) => panic!("a command was sent as a message"),
            _ => None,
        })
        .collect()
}
const LINE: &str = "/goal edit original";

/// A line is never sent from another session. It was not sent from its own
/// one either, so it has to say so and wait there.
#[test]
fn a_line_that_waits_for_the_commands_stays_in_its_session() {
    for next in ["next", "", LINE] {
        let (mut stage, jobs) = Stage::alone();
        compose(&mut stage, LINE);
        stage.act(|app, w, cx| {
            app.add_file(Attached::read("a.txt".into()), w, cx);
            app.send(w, cx);
            assert!(app.slash.routing());
        });
        compose(&mut stage, next);
        enter(&mut stage, "other");
        let list = json!([{"name":"goal","input":{"attachments":true}}]);
        stage.tell(Update::Response("commands/list", 0, Ok(list)));
        commands(&mut stage);
        assert!(executed(&jobs).is_empty());
        let empty = (String::new(), String::new(), String::new());
        assert_eq!(composed(&mut stage), empty, "this is another session");
        assert!(!stage.shows("switch-draft"));
        enter(&mut stage, "test");
        if next != LINE {
            let edit = (next.to_owned(), String::new(), String::new());
            assert_eq!(composed(&mut stage), edit);
            assert!(hint(&mut stage).contains("未发送"));
            stage.click("switch-draft");
        }
        let (text, file, error) = composed(&mut stage);
        assert_eq!((&*text, &*file), (LINE, "a.txt"));
        assert!(error.contains("未发送"), "{error}");
        // Only the user sends it.
        commands(&mut stage);
        assert!(executed(&jobs).is_empty());
        stage.act(|app, w, cx| app.send(w, cx));
        commands(&mut stage);
        let sent = executed(&jobs);
        let (id, session, line, file) = &sent[0];
        assert_eq!((&**session, &**line, &**file), ("test", LINE, "a.txt"));
        let done = Ok(json!({"result":{"kind":"success"}}));
        stage.tell(Update::Long(id.clone(), "commands/execute", done));
        assert_eq!(composed(&mut stage), empty);
        // The next text is still there as well.
        if next == "next" {
            stage.click("switch-draft");
            assert_eq!(composed(&mut stage).0, next);
        }
        assert!(!stage.shows("switch-draft"));
    }
}

/// The same holds for everything else that can keep it from being sent.
#[test]
fn a_line_that_was_not_sent_can_be_found_again() {
    let unread = |stage: &mut Stage| {
        let failed = Err(anyhow::anyhow!("closed"));
        stage.tell(Update::Response("commands/list", 0, failed));
    };
    let refused = |stage: &mut Stage| {
        let list = json!([{"name":"goal","input":{}}]);
        stage.tell(Update::Response("commands/list", 0, Ok(list)));
    };
    let lost = |stage: &mut Stage| {
        stage.act(|app, _, cx| app.offline("测试".into(), cx));
    };
    let closed = |stage: &mut Stage| {
        stage.act(|app, _, _| app.jobs = Some(std::sync::mpsc::channel().0));
        commands(stage);
    };
    type Way<'a> = (&'a str, &'a dyn Fn(&mut Stage));
    let ways: [Way; 4] = [
        ("「/goal edit original」未发送", &unread),
        ("不接受附件", &refused),
        ("未发送", &lost),
        ("未发送", &closed),
    ];
    for (reason, fail) in ways {
        for next in ["next", LINE] {
            let (mut stage, jobs) = Stage::alone();
            compose(&mut stage, LINE);
            stage.act(|app, w, cx| {
                app.add_file(Attached::read("a.txt".into()), w, cx);
                app.send(w, cx);
            });
            compose(&mut stage, next);
            fail(&mut stage);
            assert!(executed(&jobs).is_empty());
            let (text, file, error) = composed(&mut stage);
            assert!(error.contains(reason), "{error}");
            assert_eq!(text, next);
            if next != LINE {
                assert_eq!(file, "", "it belongs to the other text");
                stage.click("switch-draft");
                assert_eq!(composed(&mut stage), (LINE.into(), "a.txt".into(), error));
                stage.click("switch-draft");
                let (text, file, error) = composed(&mut stage);
                assert_eq!((&*text, &*file, &*error), (next, "", ""));
            } else {
                assert_eq!(file, "a.txt");
                assert!(!stage.shows("switch-draft"));
            }
        }
    }
}

/// How a command can end without the user getting what was asked for.
fn failures() -> [(&'static str, Option<anyhow::Result<Value>>); 4] {
    let refused = json!({"result":{"kind":"error","text":"refused"}});
    [
        ("请查看会话记录", Some(Err(anyhow::anyhow!("timeout")))),
        ("没有这条指令", Some(Ok(Value::Null))),
        ("refused", Some(Ok(refused))),
        ("请确认会话记录后重试", None),
    ]
}
/// Without a reply, the connection is lost and then there again.
fn end(stage: &mut Stage, id: &str, result: Option<anyhow::Result<Value>>) {
    match result {
        Some(result) => stage.tell(Update::Long(id.into(), "commands/execute", result)),
        None => reconnect(stage),
    }
}
/// The connection breaks off, and there is another one.
fn reconnect(stage: &mut Stage) {
    stage.act(|app, _, cx| {
        app.url = "http://127.0.0.1:1/?token=a".into();
        let jobs = app.jobs.take();
        app.offline("测试".into(), cx);
        app.jobs = jobs;
    });
    stage.tell(Update::Ready("http://127.0.0.1:1/?token=b".into()));
    stage.act(|app, _, _| app.client = "window".into());
}

/// The user goes on with the next text, or to another session, before a
/// command fails. Its line, its file and the reason stay where it was sent.
#[test]
fn a_command_that_failed_is_found_in_its_session() {
    for (at, (reason, _)) in failures().iter().enumerate() {
        for next in ["next", "", LINE] {
            for away in ["", "other", "other and back"] {
                let case = format!("{reason} / {next} / {away}");
                let (mut stage, jobs) = Stage::alone();
                commands(&mut stage);
                compose(&mut stage, LINE);
                stage.act(|app, w, cx| {
                    app.add_file(Attached::read("a.txt".into()), w, cx);
                    app.send(w, cx);
                });
                let id = executed(&jobs).remove(0).0;
                compose(&mut stage, next);
                assert!(!stage.shows("switch-draft"));
                if !away.is_empty() {
                    enter(&mut stage, "other");
                    compose(&mut stage, "for the other");
                }
                if away == "other and back" {
                    enter(&mut stage, "test");
                }
                let result = failures()[at].1.take();
                end(&mut stage, &id, result);
                if away == "other" {
                    let other = ("for the other".into(), String::new(), String::new());
                    assert_eq!(composed(&mut stage), other, "{case}");
                    assert!(!stage.shows("switch-draft"));
                    enter(&mut stage, "test");
                }
                let (text, file, error) = composed(&mut stage);
                assert_eq!(text, next, "{case}");
                if next != LINE {
                    assert_eq!(file, "", "{case}");
                    assert!(hint(&mut stage).contains(reason), "{case}");
                    stage.click("switch-draft");
                }
                let sent = composed(&mut stage);
                assert_eq!((&*sent.0, &*sent.1), (LINE, "a.txt"), "{case}");
                assert!(sent.2.contains(reason), "{case}: {}", sent.2);
                if away.is_empty() && at < 3 {
                    assert_eq!(error, sent.2, "it is said at once");
                }
                assert!(executed(&jobs).is_empty(), "it was sent again");
                assert_eq!(stage.shows("switch-draft"), next == "next");
                if next == "next" {
                    stage.click("switch-draft");
                    let edit = (next.to_owned(), String::new(), String::new());
                    assert_eq!(composed(&mut stage), edit, "{case}");
                }
            }
        }
    }
}

/// Send a line, with a file if it has a name. Returns the request.
fn run(stage: &mut Stage, jobs: &Receiver<Job>, line: &str, file: &str) -> String {
    compose(stage, line);
    stage.act(|app, w, cx| {
        if !file.is_empty() {
            app.add_file(Attached::read(file.into()), w, cx);
        }
        app.send(w, cx);
    });
    let mut sent = executed(jobs);
    assert_eq!(sent.len(), 1, "{line} was not sent");
    sent.remove(0).0
}

/// A command that reads nothing leaves the composer at once. Its line comes
/// back with the reason, as that of any other command.
#[test]
fn a_bare_command_that_failed_is_found_again() {
    for (at, (reason, _)) in failures().iter().enumerate() {
        let (mut stage, jobs) = Stage::alone();
        commands(&mut stage);
        let id = run(&mut stage, &jobs, "/compact", "");
        compose(&mut stage, "next");
        assert!(!stage.shows(EXPORTING), "this saves no log");
        enter(&mut stage, "other");
        end(&mut stage, &id, failures()[at].1.take());
        enter(&mut stage, "test");
        assert_eq!(composed(&mut stage).0, "next");
        stage.click("switch-draft");
        let (text, _, error) = composed(&mut stage);
        assert_eq!(text, "/compact");
        assert!(error.contains(reason), "{error}");
    }
}

/// A button writes nothing into the composer, and takes nothing out of it.
#[test]
fn a_button_leaves_the_composer_alone() {
    for away in [false, true] {
        for (reason, result) in [
            ("timeout", Some(Err(anyhow::anyhow!("timeout")))),
            ("", Some(Ok(json!({"result":{"kind":"success"}})))),
            ("", None),
        ] {
            let (mut stage, jobs) = Stage::alone();
            planning(&mut stage, PLAN);
            compose(&mut stage, "/plan off");
            stage.act(|app, w, cx| app.add_file(Attached::read("a.txt".into()), w, cx));
            stage.click("plan-mode");
            let (id, _, line, file) = executed(&jobs).remove(0);
            assert_eq!((&*line, &*file), ("/plan off", ""));
            if away {
                enter(&mut stage, "other");
            }
            end(&mut stage, &id, result);
            let error = composed(&mut stage).2;
            if away {
                assert_eq!(error, "", "this is another session");
            } else {
                assert!(error.contains(reason), "{error}");
            }
            enter(&mut stage, "test");
            let draft = ("/plan off".into(), "a.txt".into(), String::new());
            assert_eq!(composed(&mut stage), draft);
            assert!(!stage.shows("switch-draft"));
        }
    }
}

/// The reply can come while another session is open.
#[test]
fn a_command_uses_up_its_line_in_its_own_session() {
    for (next, file) in [(LINE, ""), ("next", ""), (LINE, "b.txt"), ("next", "b.txt")] {
        let (mut stage, jobs) = Stage::alone();
        commands(&mut stage);
        let id = run(&mut stage, &jobs, LINE, "a.txt");
        compose(&mut stage, next);
        if !file.is_empty() {
            stage.act(|app, w, cx| app.add_file(Attached::read(file.into()), w, cx));
        }
        let held = |stage: &mut Stage| stage.act(|app, _, _| app.blocked());
        assert!(held(&mut stage));
        enter(&mut stage, "other");
        assert!(!held(&mut stage), "another session has to wait");
        compose(&mut stage, LINE);
        let done = Ok(json!({"result":{"kind":"success"}}));
        end(&mut stage, &id, Some(done));
        assert_eq!(composed(&mut stage).0, LINE, "this is another session");
        enter(&mut stage, "test");
        let left = if next == LINE { "" } else { next };
        let left = (left.to_owned(), file.to_owned(), String::new());
        assert_eq!(composed(&mut stage), left);
        assert!(!stage.shows("switch-draft"));
    }
    // A bare command left the composer at once. The same text is a new line.
    for away in [false, true] {
        let (mut stage, jobs) = Stage::alone();
        commands(&mut stage);
        let id = run(&mut stage, &jobs, "/compact", "");
        assert_eq!(composed(&mut stage).0, "");
        compose(&mut stage, "/compact");
        if away {
            enter(&mut stage, "other");
        }
        let done = Ok(json!({"result":{"kind":"success"}}));
        end(&mut stage, &id, Some(done));
        enter(&mut stage, "test");
        assert_eq!(composed(&mut stage).0, "/compact");
    }
}

/// Open the page on which a session starts, with all that it needs.
fn home(stage: &mut Stage) {
    enter(stage, "");
    stage.act(|app, _, _| {
        let workspace = json!({"type":"upsert","workspace":{"workspaceId":"w"}});
        app.registry.apply(workspace);
        app.registry.selected = "w".into();
        app.default_model = "a/b".into();
    });
}
fn send(stage: &mut Stage) {
    stage.act(|app, w, cx| app.send(w, cx));
}

/// The first message creates its session. Its text and its file go there.
#[test]
fn the_first_message_moves_into_its_session() {
    let submitted = |jobs: &Receiver<Job>| {
        let submits = |job: &Job| {
            let execute = matches!(job, Job::Long(_, "commands/execute", ..));
            execute || matches!(job, Job::Begin(..) | Job::Prompt(..))
        };
        jobs.try_iter().filter(submits).collect::<Vec<_>>()
    };
    for text in ["hello", LINE] {
        let (mut stage, jobs) = Stage::alone();
        home(&mut stage);
        compose(&mut stage, text);
        stage.act(|app, w, cx| {
            app.add_file(Attached::read("a.txt".into()), w, cx);
            let draft = app.switched;
            app.send(w, cx);
            app.file_chosen("late.txt".into(), app.epoch, draft, w, cx);
            app.error.clear();
        });
        assert_eq!(composed(&mut stage).1, "a.txt", "only this one is sent");
        assert!(matches!(submitted(&jobs)[..], [Job::Begin(..)]));
        let created = Ok(json!({"sessionId":"new"}));
        stage.tell(Update::Response("session/create", 1, created));
        let mut sent = submitted(&jobs);
        // Only a line waits for the commands of its session.
        assert_eq!(sent.len(), usize::from(text != LINE));
        commands(&mut stage);
        sent.extend(submitted(&jobs));
        let (session, line, file, done) = match (text, &sent[..]) {
            ("hello", [Job::Prompt(epoch, session, line, file, _)]) => {
                let done = Update::Response("session/prompt", *epoch, Ok(json!({})));
                (&**session, &**line, file, done)
            }
            (LINE, [Job::Long(id, method @ "commands/execute", args, file)]) => {
                let text = |key: &str| args[key].as_str().unwrap();
                let done = Ok(json!({"result":{"kind":"success"}}));
                let done = Update::Long(id.clone(), method, done);
                (text("agentId"), text("line"), file, done)
            }
            _ => panic!("{text} was not sent as what it is, and once"),
        };
        assert_eq!((session, line), ("new", text));
        assert_eq!(file.as_ref().unwrap().name(), "a.txt");
        let shown = (text.to_owned(), "a.txt".to_owned(), String::new());
        assert_eq!(composed(&mut stage), shown, "it is not certain yet");
        stage.tell(done);
        assert_eq!(composed(&mut stage), Default::default());
        enter(&mut stage, "");
        assert_eq!(composed(&mut stage), Default::default());
        assert!(submitted(&jobs).is_empty(), "it was sent twice");
    }
}

/// So does what was typed since. It is complete, so Enter sends it and not the
/// first name that fits.
#[test]
fn the_next_line_moves_into_the_session_as_it_is() {
    let (mut stage, jobs) = Stage::alone();
    home(&mut stage);
    compose(&mut stage, LINE);
    send(&mut stage);
    compose(&mut stage, "/compact");
    stage.act(|app, w, cx| app.composer.update(cx, |input, cx| input.focus(w, cx)));
    let created = Ok(json!({"sessionId":"new"}));
    stage.tell(Update::Response("session/create", 1, created));
    let epoch = stage.act(|app, _, _| app.epoch);
    let state = json!({"asOf":0});
    stage.tell(Update::Snapshot(epoch, Default::default(), state));
    let list = json!([{"name":"compact-all"},{"name":"compact"},{"name":"goal","input":{}}]);
    stage.tell(Update::Response("commands/list", epoch, Ok(list)));
    let (id, session, line, _) = executed(&jobs).remove(0);
    assert_eq!((&*session, &*line), ("new", LINE));
    let done = Ok(json!({"result":{"kind":"success"}}));
    end(&mut stage, &id, Some(done));
    assert_eq!(composed(&mut stage).0, "/compact");
    stage.key("enter");
    assert_eq!(executed(&jobs).remove(0).2, "/compact");
}

/// If it does not arrive, it can be found where it was written. So can a
/// message of a session.
#[test]
fn a_message_that_failed_can_be_found_again() {
    for home in [true, false] {
        for lost in [false, true] {
            for next in ["next", "", LINE] {
                let (mut stage, jobs) = Stage::alone();
                let method = if home {
                    self::home(&mut stage);
                    "session/create"
                } else {
                    "session/prompt"
                };
                let sent = if home { LINE } else { "hello" };
                let next = if next == LINE { sent } else { next };
                compose(&mut stage, sent);
                let epoch = stage.act(|app, w, cx| {
                    app.add_file(Attached::read("a.txt".into()), w, cx);
                    app.send(w, cx);
                    app.epoch
                });
                assert!(jobs.try_iter().any(|job| match job {
                    Job::Begin(..) => home,
                    Job::Prompt(..) => !home,
                    _ => false,
                }));
                compose(&mut stage, next);
                if lost {
                    end(&mut stage, "", None);
                } else {
                    let failed = Err(anyhow::anyhow!("timeout"));
                    stage.tell(Update::Response(method, epoch, failed));
                }
                let reason = if lost {
                    "提交结果未知"
                } else {
                    "timeout"
                };
                if next != sent {
                    let (text, file, _) = composed(&mut stage);
                    assert_eq!((&*text, &*file), (next, ""));
                    assert!(hint(&mut stage).contains(reason));
                    stage.click("switch-draft");
                }
                let (text, file, error) = composed(&mut stage);
                assert_eq!((&*text, &*file), (sent, "a.txt"));
                assert!(error.contains(reason), "{error}");
                assert_eq!(stage.shows("switch-draft"), next == "next");
            }
        }
    }
    // A line can turn out to be a message after the connection was closed.
    let (mut stage, _jobs) = Stage::alone();
    compose(&mut stage, "/src holds the code");
    stage.act(|app, w, cx| {
        app.send(w, cx);
        app.jobs = Some(std::sync::mpsc::channel().0);
    });
    compose(&mut stage, "next");
    commands(&mut stage);
    skills(&mut stage, json!([]));
    assert!(hint(&mut stage).contains("无法发送"));
    stage.click("switch-draft");
    assert_eq!(composed(&mut stage).0, "/src holds the code");
    // The reason is still there after a look at another session.
    for (session, text, reason) in [
        ("", "hello", "无法创建会话"),
        ("test", "hello", "无法发送"),
        ("test", LINE, "指令未发送"),
    ] {
        let (mut stage, jobs) = Stage::alone();
        home(&mut stage);
        enter(&mut stage, session);
        commands(&mut stage);
        compose(&mut stage, text);
        drop(jobs);
        send(&mut stage);
        let kept = composed(&mut stage);
        assert!(kept.0 == text && kept.2.contains(reason), "{kept:?}");
        assert!(stage.act(|app, _, _| app.jobs.is_none()), "not connected");
        enter(&mut stage, "other");
        enter(&mut stage, session);
        assert_eq!(composed(&mut stage), kept);
    }
}

/// Messages that were sent, with their number.
fn messages(jobs: &Receiver<Job>) -> Vec<(String, uuid::Uuid)> {
    jobs.try_iter()
        .filter_map(|job| match job {
            Job::Prompt(_, _, text, _, number) => Some((text, number)),
            Job::Long(..) => panic!("a message was run as a command"),
            _ => None,
        })
        .collect()
}
fn reply(stage: &mut Stage, arrived: bool) {
    let reply = if arrived {
        Ok(json!({}))
    } else {
        Err(anyhow::anyhow!("timeout"))
    };
    let epoch = stage.act(|app, _, _| app.epoch);
    stage.tell(Update::Response("session/prompt", epoch, reply));
}
/// The commands of the session are not the same any more.
fn commands_changed(stage: &mut Stage) {
    let changed = json!({"type":"emit","event":"commands/change","args":[]});
    stage.tell(Update::Interaction(changed));
}

/// The first try may have arrived. Its number tells the Harness, whatever was
/// sent in between.
#[test]
fn a_message_is_sent_again_with_its_number() {
    for file in [None, Some("a.txt")] {
        let (mut stage, jobs) = Stage::alone();
        let attach = |stage: &mut Stage| {
            if let Some(file) = file {
                stage.act(|app, w, cx| app.add_file(Attached::read(file.into()), w, cx));
            }
        };
        let sent = |stage: &mut Stage| {
            send(stage);
            messages(&jobs).remove(0)
        };
        compose(&mut stage, "hello");
        attach(&mut stage);
        let first = sent(&mut stage);
        compose(&mut stage, "next");
        reply(&mut stage, false);
        assert_ne!(sent(&mut stage).1, first.1);
        reply(&mut stage, true);
        stage.click("switch-draft");
        for arrived in [false, false, true] {
            assert_eq!(sent(&mut stage), first);
            reply(&mut stage, arrived);
            if !arrived {
                // The same file can be chosen again.
                attach(&mut stage);
            }
        }
        // The same text is another message now. When this one fails as well,
        // each of them keeps its number.
        compose(&mut stage, "hello");
        attach(&mut stage);
        let second = sent(&mut stage);
        assert_ne!(second.1, first.1);
        compose(&mut stage, "next");
        reply(&mut stage, false);
        sent(&mut stage);
        reply(&mut stage, true);
        compose(&mut stage, "hello");
        let third = sent(&mut stage);
        assert_ne!(third.1, second.1);
        reply(&mut stage, false);
        for (number, more) in [(second.1, true), (third.1, false)] {
            stage.click("switch-draft");
            assert_eq!(sent(&mut stage).1, number);
            reply(&mut stage, true);
            assert_eq!(stage.shows("switch-draft"), more);
        }
    }
    // Typing it again is a retry as long as nothing else was sent. Once it
    // arrived, the one that was kept is not offered any more.
    let (mut stage, jobs) = Stage::alone();
    compose(&mut stage, "hello");
    send(&mut stage);
    compose(&mut stage, "next");
    reply(&mut stage, false);
    assert!(stage.shows("switch-draft"));
    compose(&mut stage, "hello");
    send(&mut stage);
    let sent = messages(&jobs);
    assert_eq!(sent[0], sent[1]);
    reply(&mut stage, true);
    assert_eq!(composed(&mut stage), Default::default());
    assert!(!stage.shows("switch-draft"));
}

/// With a file that changed it is another message. The Harness would leave it
/// out if it came with the number of the first one.
#[test]
fn a_changed_file_makes_another_message() {
    let path = std::env::temp_dir().join(format!("dsh-{}.txt", uuid::Uuid::new_v4()));
    for between in [false, true] {
        let (mut stage, jobs) = Stage::alone();
        let sent = |stage: &mut Stage, content: &str| {
            std::fs::write(&path, content).unwrap();
            let file = Attached::read(path.clone());
            stage.act(|app, w, cx| app.add_file(file, w, cx));
            send(stage);
            messages(&jobs).remove(0).1
        };
        compose(&mut stage, "hello");
        let first = sent(&mut stage, "one");
        if between {
            compose(&mut stage, "next");
            reply(&mut stage, false);
            send(&mut stage);
            reply(&mut stage, true);
            stage.click("switch-draft");
            messages(&jobs);
        } else {
            reply(&mut stage, false);
        }
        for (content, same) in [("one", true), ("two", false)] {
            let case = format!("{content}, another message in between: {between}");
            assert_eq!(sent(&mut stage, content) == first, same, "{case}");
            reply(&mut stage, false);
        }
    }
    std::fs::remove_file(&path).unwrap();
}

/// What was typed for a question that ended does not change what is in the
/// composer, which could be a line that is sent again.
#[test]
fn text_for_a_question_waits_in_its_session() {
    for away in [false, true] {
        for draft in [LINE, ""] {
            let (mut stage, jobs) = Stage::alone();
            commands(&mut stage);
            let mut kept = Default::default();
            if !draft.is_empty() {
                let id = run(&mut stage, &jobs, draft, "a.txt");
                end(&mut stage, &id, Some(Err(anyhow::anyhow!("timeout"))));
                kept = composed(&mut stage);
                assert!(kept.2.contains("timeout"));
            }
            stage.tell(question("e", "", "?"));
            stage.act(|app, _, _| app.desk.asks[0].write("typed"));
            if away {
                enter(&mut stage, "other");
            }
            let ended = json!({"type":"cancel","eventId":"e"});
            stage.tell(Update::Interaction(ended));
            if away {
                assert_eq!(composed(&mut stage), Default::default());
                assert!(!stage.shows("switch-draft"), "this is another session");
                enter(&mut stage, "test");
            }
            if !draft.is_empty() {
                assert_eq!(composed(&mut stage), kept);
                assert!(hint(&mut stage).contains("提问已结束"));
                stage.click("switch-draft");
            }
            let (text, file, _) = composed(&mut stage);
            assert_eq!((&*text, &*file), ("?\ntyped", ""));
            assert_eq!(stage.shows("switch-draft"), !draft.is_empty());
        }
    }
}

/// A question can look like a command, and so can an answer. Neither was
/// written to be run.
#[test]
fn text_for_a_question_is_sent_as_a_message() {
    for (asked, typed) in [("/goal example", "my answer"), ("", "/goal example")] {
        let (mut stage, jobs) = Stage::alone();
        commands(&mut stage);
        stage.tell(question("e", "call", asked));
        stage.click("answer-text");
        stage.write(typed);
        let ended = json!({"type":"cancel","eventId":"e"});
        stage.tell(Update::Interaction(ended));
        let text = composed(&mut stage).0;
        assert!(text.contains(asked) && text.contains(typed), "{text}");
        send(&mut stage);
        assert_eq!(messages(&jobs)[0].0, text);
    }
}

/// Each line keeps its own file and reason, whatever came after it.
#[test]
fn several_lines_that_failed_are_all_kept() {
    let (mut stage, jobs) = Stage::alone();
    commands(&mut stage);
    let refused = |text: &str| Some(Ok(json!({"result":{"kind":"error","text":text}})));
    for (line, file, reason) in [(LINE, "a.txt", "one"), ("/goal b", "b.txt", "two")] {
        let id = run(&mut stage, &jobs, line, file);
        // The user looks at the earlier one only after this one ended.
        assert!(!stage.shows("switch-draft"));
        stage.act(|app, w, cx| app.switch_draft(w, cx));
        assert_eq!(composed(&mut stage).0, line);
        compose(&mut stage, "next");
        end(&mut stage, &id, refused(reason));
    }
    let drafts = [
        ("/goal b", "b.txt", "two"),
        (LINE, "a.txt", "one"),
        ("next", "", ""),
    ];
    for (text, file, error) in drafts.iter().cycle().take(6) {
        stage.click("switch-draft");
        let shown = ((*text).into(), (*file).into(), (*error).into());
        assert_eq!(composed(&mut stage), shown);
    }
    stage.write("!");
    assert_eq!(composed(&mut stage).0, "next!");
    // Only the reason leaves with its line, not what is said about something else.
    stage.click("switch-draft");
    stage.click("switch-draft");
    assert_eq!(composed(&mut stage).0, LINE);
    stage.act(|app, _, _| app.error = "another".into());
    stage.click("switch-draft");
    assert_eq!(composed(&mut stage).2, "another");
    // A file that was chosen later does not go with a line that was sent
    // without it. The next text can also be nothing but a file.
    for (file, next) in [("a.txt", LINE), ("", LINE), ("a.txt", ""), ("", "")] {
        let (mut stage, jobs) = Stage::alone();
        commands(&mut stage);
        let id = run(&mut stage, &jobs, LINE, file);
        compose(&mut stage, next);
        stage.act(|app, w, cx| app.add_file(Attached::read("b.txt".into()), w, cx));
        end(&mut stage, &id, refused("one"));
        for (text, file, error) in [
            (next, "b.txt", "one"),
            (LINE, file, "one"),
            (next, "b.txt", ""),
        ] {
            let shown = (text.into(), file.into(), error.into());
            assert_eq!(composed(&mut stage), shown);
            stage.click("switch-draft");
        }
    }
}

/// The client handles these itself. Their lines are done at once.
#[test]
fn a_command_of_the_client_leaves_the_composer() {
    for (id, line, panel) in [
        (
            "permission-presets",
            "/permission",
            crate::Panel::Permissions,
        ),
        ("session-log-export", "/export", crate::Panel::Chat),
    ] {
        let (mut stage, jobs) = Stage::alone();
        let list = json!([{"name":line[1..],"definitionId":format!("@deepseek-ai/dsh-{id}")}]);
        stage.tell(Update::Response("commands/list", 0, Ok(list)));
        compose(&mut stage, line);
        send(&mut stage);
        assert_eq!(composed(&mut stage), Default::default());
        assert!(stage.act(|app, _, _| app.panel == panel));
        assert!(executed(&jobs).is_empty());
    }
}

/// The end of the dialog that /export opens.
fn choose(stage: &mut Stage, session: &str, place: anyhow::Result<Option<&str>>) {
    let line = Draft {
        text: "/export".into(),
        command: Some(true),
        ..Draft::default()
    };
    let choose = |name| crate::place::Place::choose(std::env::temp_dir().join(name)).unwrap();
    let place = place.map(|name| name.map(choose));
    stage.act(|app, _, cx| app.archive_chosen(session.into(), line, place, cx));
}
/// Start to save the log of the open session. Returns the request.
fn export(stage: &mut Stage, jobs: &Receiver<Job>) -> String {
    let (session, epoch) = stage.act(|app, _, _| (app.session.clone(), app.epoch));
    let list = json!([{"name":"export","definitionId":"@deepseek-ai/dsh-session-log-export"}]);
    stage.tell(Update::Response("commands/list", epoch, Ok(list)));
    compose(stage, "/export");
    send(stage);
    assert_eq!(composed(stage), Default::default());
    choose(stage, &session, Ok(Some("log.zip")));
    let id = jobs.try_iter().find_map(|job| match job {
        Job::Export(id, of, _) => Some((id, of)),
        _ => None,
    });
    let (id, of) = id.expect("nothing was asked for");
    assert_eq!(of, session);
    id
}
const EXPORTING: &str = "text 正在导出会话日志…";

/// The command asks where to save the log. It is that of the session in which
/// it was given, also when another one is open by then.
#[test]
fn an_export_goes_where_the_user_wants_it() {
    // Only this context can answer the dialog.
    let mut cx = gpui::TestAppContext::single();
    let mut app = None;
    let window = cx.add_window(|w, cx| {
        gpui_component::init(cx);
        crate::shells::bind_keys(cx);
        let args = ["--demo", "1"].map(String::from);
        let desktop = cx.new(|cx| Desktop::new(crate::Host::default(), None, &args, w, cx));
        app = Some(desktop.clone());
        gpui_component::Root::new(desktop, w, cx)
    });
    let (app, cx) = (
        app.unwrap(),
        &mut gpui::VisualTestContext::from_window(*window, &cx),
    );
    let (jobs, requests) = std::sync::mpsc::channel();
    let list = json!([{"name":"export","definitionId":"@deepseek-ai/dsh-session-log-export"}]);
    app.update_in(cx, |app, w, cx| {
        app.demo = false;
        app.registry.ready = true;
        app.client = "window".into();
        app.jobs = Some(jobs);
        app.apply(Update::Response("commands/list", 0, Ok(list)), w, cx);
        let composer = app.composer.clone();
        composer.update(cx, |input, cx| input.set_value("/export", w, cx));
        app.send(w, cx);
    });
    assert!(cx.did_prompt_for_new_path());
    app.update_in(cx, |app, w, cx| app.select("other".into(), w, cx));
    let folder = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir(&folder).unwrap();
    let file = folder.join("log.zip");
    cx.simulate_new_path_selection(|_| Some(file.clone()));
    cx.run_until_parked();
    let mut exports = requests.try_iter().filter_map(|job| match job {
        Job::Export(_, session, place) => Some((session, place)),
        _ => None,
    });
    let (session, place) = exports.next().expect("nothing was asked for");
    assert!(session == "test" && exports.next().is_none());
    place.save(&mut &b"log"[..]).unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), b"log");
    std::fs::remove_dir_all(folder).unwrap();
}

/// The user goes on while the log is saved. If that fails, the line and the
/// reason are in the session that it was for.
#[test]
fn an_export_that_failed_is_found_in_its_session() {
    for away in [false, true] {
        for lost in [false, true] {
            let (mut stage, jobs) = Stage::alone();
            let id = export(&mut stage, &jobs);
            assert!(stage.shows(EXPORTING));
            compose(&mut stage, "next");
            if away {
                enter(&mut stage, "other");
                assert!(!stage.shows(EXPORTING), "this is another session");
            }
            if lost {
                reconnect(&mut stage);
            } else {
                let full = Err(anyhow::anyhow!("disk is full"));
                stage.tell(Update::Long(id, "session.export", full));
            }
            if away {
                assert_eq!(composed(&mut stage), Default::default());
                assert!(!stage.shows("switch-draft"));
                enter(&mut stage, "test");
            }
            assert!(!stage.shows(EXPORTING));
            assert_eq!(composed(&mut stage).0, "next");
            stage.click("switch-draft");
            let (text, _, error) = composed(&mut stage);
            assert_eq!(text, "/export");
            let reason = if lost {
                "不确定日志是否已导出"
            } else {
                "disk is full"
            };
            assert!(error.contains(reason), "{error}");
        }
    }
}

/// Each session tells about its own file, until the user goes on there.
#[test]
fn an_export_is_told_about_in_its_session() {
    let (mut stage, jobs) = Stage::alone();
    let done = |stage: &mut Stage, id: String, path: &str| {
        let saved = Ok(json!({"path":path}));
        stage.tell(Update::Long(id, "session.export", saved));
    };
    let told = |stage: &mut Stage| {
        ["a", "b"].map(|name| stage.shows(&format!("text 会话日志已导出到 {name}")))
    };
    let first = export(&mut stage, &jobs);
    enter(&mut stage, "other");
    let second = export(&mut stage, &jobs);
    done(&mut stage, first, "a");
    assert_eq!(told(&mut stage), [false, false]);
    assert!(stage.shows(EXPORTING), "this one is not done");
    done(&mut stage, second, "b");
    assert_eq!(told(&mut stage), [false, true]);
    enter(&mut stage, "test");
    assert_eq!(told(&mut stage), [true, false]);
    assert!(!stage.shows("switch-draft") && !stage.shows(EXPORTING));
    stage.act(|app, w, cx| app.composer.update(cx, |input, cx| input.focus(w, cx)));
    stage.write("n");
    assert_eq!(told(&mut stage), [false, false]);
    enter(&mut stage, "other");
    assert_eq!(told(&mut stage), [false, true]);
}

/// Closing the dialog is a decision. That there is none, or nobody to ask for
/// the log, is not.
#[test]
fn an_export_can_be_given_up() {
    for away in [false, true] {
        for (place, connected, reason) in [
            (Ok(None), true, ""),
            (Err(anyhow::anyhow!("no portal")), true, "no portal"),
            (Ok(Some("log.zip")), false, "未连接"),
        ] {
            let (mut stage, jobs) = Stage::alone();
            if away {
                enter(&mut stage, "other");
            }
            if !connected {
                stage.act(|app, _, _| app.jobs = None);
            }
            choose(&mut stage, "test", place);
            assert!(!jobs.try_iter().any(|job| matches!(job, Job::Export(..))));
            if away {
                assert_eq!(composed(&mut stage), Default::default());
                assert!(!stage.shows("switch-draft"));
                enter(&mut stage, "test");
            }
            assert_eq!(stage.shows("switch-draft"), !reason.is_empty());
            if !reason.is_empty() {
                stage.click("switch-draft");
                let (text, _, error) = composed(&mut stage);
                assert_eq!(text, "/export");
                assert!(error.contains(reason), "{error}");
            }
        }
    }
}

/// The same line can fail twice. Each result is said beside its own.
#[test]
fn two_results_of_the_same_line_are_both_kept() {
    let (mut stage, jobs) = Stage::alone();
    commands(&mut stage);
    let [first, second, _] = [(); 3].map(|()| run(&mut stage, &jobs, "/compact", ""));
    end(&mut stage, &first, Some(Err(anyhow::anyhow!("timeout"))));
    stage.click("switch-draft");
    end(&mut stage, &second, Some(Ok(Value::Null)));
    for _ in 0..2 {
        assert!(composed(&mut stage).2.contains("timeout"));
        assert!(hint(&mut stage).contains("没有这条指令"));
        stage.click("switch-draft");
        assert!(composed(&mut stage).2.contains("没有这条指令"));
        assert!(hint(&mut stage).contains("timeout"));
        stage.click("switch-draft");
    }
    // A lost connection is said at once, whatever is in the composer.
    stage.act(|app, _, cx| app.offline("测试".into(), cx));
    assert_eq!(composed(&mut stage).2, "测试");
    assert!(hint(&mut stage).contains("提交结果未知"));
    // So is the result of a message.
    let (mut stage, jobs) = Stage::alone();
    commands(&mut stage);
    let id = run(&mut stage, &jobs, "/compact", "");
    compose(&mut stage, "hello");
    send(&mut stage);
    compose(&mut stage, "/compact");
    end(&mut stage, &id, Some(Ok(Value::Null)));
    reply(&mut stage, false);
    assert!(composed(&mut stage).2.contains("没有这条指令"));
    assert!(hint(&mut stage).contains("timeout"));
    // What has no draft is only said here.
    let failed = Err(anyhow::anyhow!("unreadable"));
    stage.tell(Update::Response("models/catalog", 0, failed));
    assert_eq!(composed(&mut stage).2, "unreadable");
}

/// The same text can be sent again while the first try runs. If that one fails,
/// it is back in the composer, and the success of the other does not take it.
#[test]
fn a_success_leaves_an_earlier_try_alone() {
    let success = || Some(Ok(json!({"result":{"kind":"success"}})));
    for (list, away) in [
        (json!([{"name":"compact"}]), false),
        (json!([{"name":"compact","input":{}}]), false),
        (json!([{"name":"compact","input":{}}]), true),
    ] {
        let (mut stage, jobs) = Stage::alone();
        commands(&mut stage);
        let first = run(&mut stage, &jobs, "/compact", "");
        commands_changed(&mut stage);
        compose(&mut stage, "/compact");
        send(&mut stage);
        end(&mut stage, &first, Some(Err(anyhow::anyhow!("timeout"))));
        let kept = composed(&mut stage);
        assert!(kept.2.contains("timeout"));
        stage.tell(Update::Response("commands/list", 0, Ok(list)));
        let (second, ..) = executed(&jobs).remove(0);
        if away {
            enter(&mut stage, "other");
        }
        end(&mut stage, &second, success());
        enter(&mut stage, "other");
        enter(&mut stage, "test");
        assert_eq!(composed(&mut stage), kept);
    }
}

/// A line can be sent after it waited. By then, the composer can hold one that
/// failed.
#[test]
fn a_line_that_waited_leaves_the_next_one_alone() {
    let (mut stage, jobs) = Stage::alone();
    commands(&mut stage);
    let id = run(&mut stage, &jobs, "/compact", "");
    commands_changed(&mut stage);
    compose(&mut stage, "/src holds the code");
    send(&mut stage);
    compose(&mut stage, "/compact");
    end(&mut stage, &id, Some(Err(anyhow::anyhow!("timeout"))));
    let kept = composed(&mut stage);
    assert!(kept.2.contains("timeout"));
    stage.tell(Update::Response("commands/list", 0, Ok(json!([]))));
    skills(&mut stage, json!([]));
    assert_eq!(messages(&jobs)[0].0, "/src holds the code");
    reply(&mut stage, true);
    enter(&mut stage, "other");
    enter(&mut stage, "test");
    assert_eq!(composed(&mut stage), kept);
}

/// The menu of a name would cover the button, and a second click would run
/// what is under it.
#[test]
fn switching_twice_brings_the_first_draft_back() {
    let (mut stage, jobs) = Stage::alone();
    let list = json!([{"name":"compact-all"},{"name":"compact"}]);
    stage.tell(Update::Response("commands/list", 0, Ok(list)));
    let id = run(&mut stage, &jobs, "/compact", "");
    compose(&mut stage, "next");
    end(&mut stage, &id, Some(Err(anyhow::anyhow!("timeout"))));
    assert!(stage.shows("switch-draft"));
    let button = crate::view::MARKS.with_borrow(|marks| marks["switch-draft"].center());
    for text in ["/compact", "next", "/compact"] {
        stage.click_at(button);
        assert_eq!(composed(&mut stage).0, text);
        assert!(executed(&jobs).is_empty(), "it was sent again");
    }
    // Enter sends this line, not the first name that fits.
    stage.key("enter");
    assert_eq!(executed(&jobs).remove(0).2, "/compact");
}

/// The menu helps to write a name. It leaves a line alone that is complete,
/// and is back with the next change.
#[test]
fn the_menu_opens_for_what_is_typed() {
    let (mut stage, _jobs) = Stage::alone();
    commands(&mut stage);
    stage.act(|app, w, cx| app.composer.update(cx, |input, cx| input.focus(w, cx)));
    stage.write("/co");
    assert!(stage.shows("slash-compact"));
    stage.key("escape");
    assert!(!stage.shows("slash-compact"));
    stage.write("m");
    stage.key("backspace");
    assert!(stage.shows("slash-compact"), "the user typed since");
    stage.write("m");
    // A draft goes on at its end.
    enter(&mut stage, "other");
    enter(&mut stage, "test");
    commands(&mut stage);
    assert!(!stage.shows("slash-compact"));
    stage.write("p");
    assert_eq!(composed(&mut stage).0, "/comp");
    assert!(stage.shows("slash-compact"));
    // A name that was picked is complete as well. This one takes no file.
    stage.act(|app, w, cx| app.add_file(Attached::read("a.txt".into()), w, cx));
    stage.key("enter");
    let refused = composed(&mut stage);
    assert_eq!((&*refused.0, &*refused.1), ("/compact", "a.txt"));
    assert!(refused.2.contains("不接受附件"));
    assert!(!stage.shows("slash-compact"));
    enter(&mut stage, "other");
    enter(&mut stage, "test");
    assert_eq!(composed(&mut stage), refused, "the reason is gone");
    // Without the file, the line is another one.
    stage.act(|app, w, cx| app.detach(w, cx));
    enter(&mut stage, "other");
    enter(&mut stage, "test");
    assert_eq!(composed(&mut stage).2, "");
}

/// The commands can change while the menu is open. The keys go by what it
/// shows, and the highlight stays on its command, or goes with it.
#[test]
fn the_highlighted_command_is_the_one_that_runs() {
    let list = |stage: &mut Stage, names: &[&str]| {
        let list = names.iter().map(|name| json!({"name":name}));
        let list = Ok(list.collect());
        stage.tell(Update::Response("commands/list", 0, list));
    };
    for (names, kept, down, up) in [
        (&["compact"][..], None, "compact", "compact"),
        (&["code", "compact"], None, "code", "compact"),
        (
            &["code", "compact", "copy"],
            Some("copy"),
            "code",
            "compact",
        ),
        (&["copy", "compact"], Some("copy"), "compact", "compact"),
    ] {
        for (moved, expected) in [("", kept), ("down", Some(down)), ("up", Some(up))] {
            let (mut stage, jobs) = Stage::alone();
            list(&mut stage, &["compact", "copy"]);
            stage.act(|app, w, cx| app.composer.update(cx, |input, cx| input.focus(w, cx)));
            stage.write("/co");
            stage.key("down");
            assert!(stage.shows("highlight-copy"));
            commands_changed(&mut stage);
            list(&mut stage, names);
            if !moved.is_empty() {
                stage.key(moved);
            }
            for name in names {
                let shown = stage.shows(&format!("highlight-{name}"));
                assert_eq!(shown, Some(*name) == expected, "{name} of {names:?}");
            }
            stage.key("enter");
            let lines = executed(&jobs).into_iter().map(|sent| sent.2);
            let expected = expected.map(|name| format!("/{name}"));
            assert_eq!(lines.collect::<Vec<_>>(), Vec::from_iter(expected));
        }
    }
    // One that was gone is there again, but nobody chose it.
    for (next, expected) in [
        ("", None),
        ("down", Some("/compact")),
        ("up", Some("/copy")),
        ("p", Some("/copy")),
    ] {
        for skill in [false, true] {
            let (mut stage, jobs) = Stage::alone();
            let show = |stage: &mut Stage, names: &[&str]| {
                commands_changed(stage);
                list(stage, if skill { &names[..1] } else { names });
                let named = |name: &&str| json!({"name":name,"description":""});
                let known = names[1..].iter().filter(|_| skill).map(named);
                skills(stage, known.collect());
            };
            show(&mut stage, &["compact", "copy"]);
            stage.act(|app, w, cx| app.composer.update(cx, |input, cx| input.focus(w, cx)));
            stage.write("/co");
            stage.key("down");
            assert!(stage.shows("highlight-copy"));
            show(&mut stage, &["compact"]);
            show(&mut stage, &["compact", "copy"]);
            assert!(stage.shows("slash-copy") && !stage.shows("highlight-copy"));
            match next {
                "p" => stage.write(next),
                "" => (),
                key => stage.key(key),
            }
            stage.key("enter");
            let lines = executed(&jobs).into_iter().map(|sent| sent.2);
            // A skill is only written down, and not sent yet.
            let ran = expected.filter(|line| !(skill && *line == "/copy"));
            assert_eq!(lines.collect::<Vec<_>>(), Vec::from_iter(ran), "{next}");
            if skill && expected == Some("/copy") {
                assert_eq!(composed(&mut stage).0, "/copy ");
            }
        }
    }
    // Entries move, also while the button is held.
    let (mut stage, jobs) = Stage::alone();
    list(&mut stage, &["compact", "copy"]);
    stage.act(|app, w, cx| app.composer.update(cx, |input, cx| input.focus(w, cx)));
    stage.write("/co");
    let at = stage.place("slash-copy").center();
    stage.press_at(at);
    list(&mut stage, &["code", "compact"]);
    stage.release_at(at);
    assert!(executed(&jobs).is_empty());
    stage.click_at(at);
    assert_eq!(executed(&jobs)[0].2, "/compact");
    // A command can also take the place of a skill that has its name.
    let (mut stage, jobs) = Stage::alone();
    list(&mut stage, &[]);
    skills(&mut stage, json!([{"name":"note","description":""}]));
    stage.act(|app, w, cx| app.composer.update(cx, |input, cx| input.focus(w, cx)));
    stage.write("/no");
    let at = stage.place("slash-note").center();
    stage.press_at(at);
    list(&mut stage, &["note"]);
    stage.release_at(at);
    assert!(executed(&jobs).is_empty());
    // Or that of another command.
    stage.press_at(at);
    let other = json!([{"name":"note","description":"other"}]);
    stage.tell(Update::Response("commands/list", 0, Ok(other)));
    stage.release_at(at);
    assert!(executed(&jobs).is_empty());
    stage.click_at(at);
    assert_eq!(executed(&jobs)[0].2, "/note");
    // For another text, the first one is the best.
    let (mut stage, _jobs) = Stage::alone();
    list(&mut stage, &["compact", "copy"]);
    stage.act(|app, w, cx| app.composer.update(cx, |input, cx| input.focus(w, cx)));
    stage.write("/c");
    stage.key("down");
    assert!(stage.shows("highlight-copy"));
    stage.write("o");
    assert!(stage.shows("highlight-compact"));
}

/// A plugin can take its command away. Its line does not turn into a message
/// by being sent again.
#[test]
fn a_command_that_is_gone_is_not_sent_as_a_message() {
    for file in ["a.txt", ""] {
        let (mut stage, jobs) = Stage::alone();
        let list = json!([{"name":"goal","input":{}}]);
        stage.tell(Update::Response("commands/list", 0, Ok(list)));
        // Either the list knows the command, or also the Harness did.
        if file.is_empty() {
            let id = run(&mut stage, &jobs, LINE, file);
            compose(&mut stage, "next");
            end(&mut stage, &id, Some(Ok(Value::Null)));
            stage.click("switch-draft");
        } else {
            compose(&mut stage, LINE);
            stage.act(|app, w, cx| {
                app.add_file(Attached::read(file.into()), w, cx);
                app.send(w, cx);
            });
        }
        commands_changed(&mut stage);
        for attached in [file, file, "b.txt"] {
            if attached != file {
                stage.act(|app, w, cx| app.add_file(Attached::read(attached.into()), w, cx));
            }
            send(&mut stage);
            stage.tell(Update::Response("commands/list", 0, Ok(json!([]))));
            skills(&mut stage, json!([]));
            assert!(executed(&jobs).is_empty());
            let (text, file, error) = composed(&mut stage);
            assert_eq!((&*text, &*file), (LINE, attached));
            assert!(error.contains("没有这条指令，未发送"), "{error}");
        }
        // As the reason says, it can go without the slash.
        compose(&mut stage, "goal more");
        send(&mut stage);
        assert_eq!(messages(&jobs)[0].0, "goal more");
    }
}

/// The same while it is written. The user saw that it is a command, so it is
/// not for the model, whatever happens to the command until it is sent.
#[test]
fn a_line_stays_a_command_while_it_is_written() {
    let listed = |stage: &mut Stage, list: &Value| {
        let epoch = stage.act(|app, _, _| app.epoch);
        stage.tell(Update::Response("commands/list", epoch, Ok(list.clone())));
        skills(stage, json!([]));
    };
    let changed = |stage: &mut Stage, list: &Value| {
        commands_changed(stage);
        listed(stage, list);
    };
    let focus = |stage: &mut Stage| {
        stage.act(|app, w, cx| app.composer.update(cx, |input, cx| input.focus(w, cx)));
    };
    // It is picked from the menu or written by hand, and the command is gone
    // or takes no text any more. Meanwhile, the user can go on writing, look
    // at another session or lose the connection. They can also write it only
    // after that, out of habit.
    for picked in [false, true] {
        for left in [json!([]), json!([{"name":"note"}])] {
            for way in ["", "written on", "away", "offline", "late"] {
                if picked && way == "late" {
                    continue;
                }
                let (mut stage, jobs) = Stage::alone();
                // At first, the command read nothing.
                listed(&mut stage, &json!([{"name":"note"}]));
                commands(&mut stage);
                focus(&mut stage);
                if picked {
                    stage.write("/no");
                    stage.key("enter");
                    stage.write("example");
                } else if way != "late" {
                    stage.write("/note example");
                }
                changed(&mut stage, &left);
                let mut text = String::from("/note example");
                match way {
                    "late" => stage.write(&text),
                    "written on" => {
                        stage.write("!");
                        text += "!";
                    }
                    "away" => {
                        enter(&mut stage, "other");
                        enter(&mut stage, "test");
                    }
                    "offline" => {
                        end(&mut stage, "", None);
                        enter(&mut stage, "test");
                    }
                    _ => (),
                }
                send(&mut stage);
                if matches!(way, "away" | "offline") {
                    listed(&mut stage, &left);
                }
                assert!(messages(&jobs).is_empty(), "{picked} {left} {way}");
                let shown = composed(&mut stage);
                assert_eq!(shown.0, text);
                assert!(shown.2.contains("没有这条指令，未发送"), "{}", shown.2);
            }
        }
    }
    // Another session never had it, and a command that is back is one.
    let (mut stage, jobs) = Stage::alone();
    commands(&mut stage);
    enter(&mut stage, "other");
    listed(&mut stage, &json!([]));
    compose(&mut stage, "/note example");
    send(&mut stage);
    assert_eq!(messages(&jobs)[0].0, "/note example");
    reply(&mut stage, true);
    enter(&mut stage, "test");
    compose(&mut stage, "/note example");
    changed(&mut stage, &json!([]));
    changed(&mut stage, &json!([{"name":"note","input":{}}]));
    send(&mut stage);
    assert_eq!(executed(&jobs)[0].2, "/note example");
}

/// A skill can take the name of a command that is gone. It goes to the model,
/// so the user has to pick it.
#[test]
fn a_skill_with_the_name_of_a_command_has_to_be_picked() {
    let (mut stage, jobs) = Stage::alone();
    commands(&mut stage);
    commands_changed(&mut stage);
    compose(&mut stage, "/note example");
    stage.tell(Update::Response("commands/list", 0, Ok(json!([]))));
    skills(&mut stage, json!([{"name":"note","description":""}]));
    send(&mut stage);
    assert!(messages(&jobs).is_empty());
    assert!(composed(&mut stage).2.contains("从列表里选择"));
    pick_note(&mut stage);
    assert_eq!(composed(&mut stage).2, "", "the user did what it says");
    // It is not the answer to anything else.
    stage.act(|app, _, _| app.error = "offline".into());
    pick_note(&mut stage);
    assert_eq!(composed(&mut stage).2, "offline");
    stage.write("example");
    send(&mut stage);
    assert_eq!(messages(&jobs)[0].0, "/note example");
    reply(&mut stage, true);
    // The command is back while the next line for the skill is written.
    let back = |stage: &mut Stage| {
        commands_changed(stage);
        let epoch = stage.act(|app, _, _| app.epoch);
        let list = Ok(json!([{"name":"note","input":{}}]));
        stage.tell(Update::Response("commands/list", epoch, list));
    };
    for (line, away) in [("/note more", false), ("/note again", true)] {
        compose(&mut stage, line);
        if away {
            enter(&mut stage, "other");
            enter(&mut stage, "test");
        }
        back(&mut stage);
        send(&mut stage);
        assert!(executed(&jobs).is_empty(), "it was for the model");
        let (text, _, error) = composed(&mut stage);
        assert_eq!(text, line);
        assert!(error.contains("从列表里选择"), "{error}");
    }
    // Nothing was picked in the other session.
    enter(&mut stage, "other");
    back(&mut stage);
    compose(&mut stage, "/note there");
    send(&mut stage);
    assert_eq!(executed(&jobs)[0].2, "/note there");
    enter(&mut stage, "test");
    back(&mut stage);
    // As the reason says, it can be picked as well, for the same text.
    pick_note(&mut stage);
    stage.write("again");
    send(&mut stage);
    assert_eq!(executed(&jobs)[0].2, "/note again");
}
/// Take the first entry of the menu for this name.
fn pick_note(stage: &mut Stage) {
    compose(stage, "");
    stage.act(|app, w, cx| app.composer.update(cx, |input, cx| input.focus(w, cx)));
    stage.write("/no");
    stage.key("enter");
}

/// A session can have several drafts. What is picked for one of them says
/// nothing about the others.
#[test]
fn a_name_means_what_was_picked_in_its_own_draft() {
    let command = json!([{"name":"note","input":{}}]);
    for lists in [[json!([]), command.clone()], [command, json!([])]] {
        let (mut stage, jobs) = Stage::alone();
        let pick = |stage: &mut Stage, list: &Value, rest: &str| {
            commands_changed(stage);
            stage.tell(Update::Response("commands/list", 0, Ok(list.clone())));
            skills(stage, json!([{"name":"note","description":""}]));
            pick_note(stage);
            stage.write(rest);
        };
        // A message that comes back is the other draft.
        compose(&mut stage, "hello");
        send(&mut stage);
        compose(&mut stage, "next");
        reply(&mut stage, false);
        assert_eq!(messages(&jobs).len(), 1);
        pick(&mut stage, &lists[0], "first");
        stage.click("switch-draft");
        assert_eq!(composed(&mut stage).0, "hello");
        pick(&mut stage, &lists[1], "second");
        stage.click("switch-draft");
        assert_eq!(composed(&mut stage).0, "/note first");
        send(&mut stage);
        let sent = |job| matches!(job, Job::Prompt(..) | Job::Long(_, "commands/execute", ..));
        assert!(!jobs.try_iter().any(sent), "{lists:?}");
        assert!(composed(&mut stage).2.contains("从列表里选择"));
        // The other one is sent as it was picked.
        stage.click("switch-draft");
        assert_eq!(composed(&mut stage).0, "/note second");
        send(&mut stage);
        assert!(jobs.try_iter().any(sent), "{lists:?}");
    }
}

/// Another plugin can take a name while its line is written. What follows the
/// name is not for that one, until the user writes or picks the name again.
#[test]
fn a_line_goes_only_to_what_its_name_stood_for() {
    type Lists = (Value, Value);
    let command = |id: &str, about: &str| -> Lists {
        let mut command = json!({"name":"note","description":about,"input":{}});
        if !id.is_empty() {
            command["definitionId"] = json!(id);
        }
        (json!([command]), Value::Null)
    };
    let skill = |path: &str, about: &str| -> Lists {
        let skill = json!({"name":"note","path":path,"description":about});
        (json!([]), json!([skill]))
    };
    let nothing = (json!([]), json!([]));
    let bare = |id: &str| (json!([{"name":"note","definitionId":id}]), Value::Null);
    // An empty id says as little as none.
    let blank = |about: &str| -> Lists {
        let (mut list, skills) = command("a", about);
        list[0]["definitionId"] = json!("");
        (list, skills)
    };
    let cases = [
        (blank("x"), blank("y"), "不再是写下时的那条指令"),
        (
            command("a", "x"),
            command("b", "x"),
            "不再是写下时的那条指令",
        ),
        (command("", "x"), command("", "y"), "不再是写下时的那条指令"),
        (
            command("", "x"),
            command("a", "x"),
            "不再是写下时的那条指令",
        ),
        (skill("a", "x"), skill("b", "x"), "不再是写下时的那个技能"),
        (skill("a", "x"), nothing.clone(), "不再是写下时的那个技能"),
        (nothing.clone(), command("a", "x"), "现在有同名的指令"),
        (nothing.clone(), skill("a", "x"), "现在有同名的技能"),
        // It is the same one, but reads a text only now.
        (bare("a"), command("a", "x"), "现在有同名的指令"),
        // It only says something else about itself.
        (command("a", "x"), command("a", "y"), ""),
        (skill("a", "x"), skill("a", "y"), ""),
    ];
    let list = |stage: &mut Stage, (commands, skills): &Lists| {
        let epoch = stage.act(|app, _, _| app.epoch);
        let list = Ok(commands.clone());
        stage.tell(Update::Response("commands/list", epoch, list));
        let list = match skills {
            Value::Null => Err(anyhow::anyhow!("no skills in this session")),
            _ => Ok(json!({"skills":skills})),
        };
        stage.tell(Update::Response("skills/list", epoch, list));
    };
    let sent = |jobs: &Receiver<Job>| {
        let line =
            |job: &Job| matches!(job, Job::Prompt(..) | Job::Long(_, "commands/execute", ..));
        jobs.try_iter().find(line)
    };
    for (before, after, reason) in &cases {
        for way in ["", "picked", "early", "away", "failed", "old menu"] {
            let listed = *before != nothing;
            if way == "picked" && (!listed || *before == bare("a")) {
                continue;
            }
            let case = format!("{before:?} {after:?} {way}");
            let (mut stage, jobs) = Stage::alone();
            if way != "early" {
                list(&mut stage, before);
            }
            stage.act(|app, w, cx| app.composer.update(cx, |input, cx| input.focus(w, cx)));
            if way == "picked" {
                stage.write("/no");
                stage.key("enter");
                stage.write("example");
            } else if way == "old menu" {
                // It is still there while the lists are read again.
                stage.write("/no");
                commands_changed(&mut stage);
                assert_eq!(stage.shows("highlight-note"), listed);
                stage.write("te example");
            } else {
                stage.write("/note example");
            }
            if way == "early" {
                list(&mut stage, before);
            }
            if matches!(way, "early" | "away") {
                enter(&mut stage, "other");
                enter(&mut stage, "test");
            } else if way == "failed" {
                send(&mut stage);
                match sent(&jobs).unwrap() {
                    Job::Long(id, ..) => {
                        end(&mut stage, &id, Some(Err(anyhow::anyhow!("timeout"))));
                    }
                    _ => reply(&mut stage, false),
                }
            }
            if way != "old menu" {
                commands_changed(&mut stage);
            }
            list(&mut stage, after);
            send(&mut stage);
            assert_eq!(sent(&jobs).is_some(), reason.is_empty(), "{case}");
            if reason.is_empty() {
                continue;
            }
            let (text, _, error) = composed(&mut stage);
            assert_eq!(text, "/note example");
            assert!(error.contains(reason), "{case}: {error}");
            // What follows the name stays.
            stage.act(|app, w, cx| {
                app.composer.update(cx, |input, cx| {
                    input.set_selected_range(1..5, cx);
                    input.focus(w, cx);
                });
            });
            stage.write("note");
            assert_eq!(composed(&mut stage).0, "/note example");
            send(&mut stage);
            assert!(sent(&jobs).is_some(), "{case}");
        }
    }
    // A command that reads nothing does not run with text behind it. This is
    // a message, whatever has the name.
    let (mut stage, jobs) = Stage::alone();
    list(&mut stage, &bare("a"));
    stage.act(|app, w, cx| app.composer.update(cx, |input, cx| input.focus(w, cx)));
    stage.write("/note example");
    list(&mut stage, &bare("b"));
    send(&mut stage);
    assert_eq!(messages(&jobs)[0].0, "/note example");
    // Alone, it is the same one whether it reads a text or not, also when it is
    // written after the change.
    let (reads, alone) = (command("a", "x"), bare("a"));
    for (before, after) in [(&alone, &reads), (&reads, &alone)] {
        for late in [false, true] {
            let (mut stage, jobs) = Stage::alone();
            list(&mut stage, before);
            focus(&mut stage);
            if !late {
                stage.write("/note");
            }
            commands_changed(&mut stage);
            list(&mut stage, after);
            if late {
                stage.write("/note");
            }
            send(&mut stage);
            assert_eq!(executed(&jobs)[0].2, "/note");
        }
    }
    // What was picked says nothing about another name.
    let (mut stage, jobs) = Stage::alone();
    list(&mut stage, &skill("a", "x"));
    pick_note(&mut stage);
    commands(&mut stage);
    compose(&mut stage, LINE);
    send(&mut stage);
    assert_eq!(executed(&jobs)[0].2, LINE);
}

/// Commands and skills are two lists. As long as one of them is missing, a name
/// can still stand for something that nobody knows of.
#[test]
fn a_line_waits_until_its_name_is_known() {
    // Both are asked for with the slash, once.
    let (mut stage, jobs) = Stage::alone();
    focus(&mut stage);
    for letter in ["/", "n", "o"] {
        stage.write(letter);
    }
    let asked = jobs.try_iter().filter_map(|job| match job {
        Job::Call(method @ ("commands/list" | "skills/list"), ..) => Some(method),
        _ => None,
    });
    assert_eq!(asked.collect::<Vec<_>>(), ["commands/list", "skills/list"]);
    let skill = |path: &str| json!({"skills":[{"name":"note","path":path}]});
    let give = |stage: &mut Stage, method, list| {
        stage.tell(Update::Response(method, 0, list));
    };
    let commands = || ("commands/list", Ok(json!([])));
    for (path, goes) in [("a", true), ("b", false)] {
        for skills_first in [false, true] {
            let (mut stage, jobs) = Stage::alone();
            give(&mut stage, "commands/list", Ok(json!([])));
            give(&mut stage, "skills/list", Ok(skill("a")));
            pick_note(&mut stage);
            stage.write("example");
            commands_changed(&mut stage);
            send(&mut stage);
            // After another change, what was asked for before is out of date.
            commands_changed(&mut stage);
            give(&mut stage, "commands/list", Ok(json!([])));
            give(&mut stage, "skills/list", Ok(skill("a")));
            let mut news = [commands(), ("skills/list", Ok(skill(path)))];
            if skills_first {
                news.reverse();
            }
            for (at, (method, list)) in news.into_iter().enumerate() {
                assert!(messages(&jobs).is_empty(), "{path} {at}");
                give(&mut stage, method, list);
            }
            assert_eq!(messages(&jobs).len(), usize::from(goes), "{path}");
            let (text, _, error) = composed(&mut stage);
            assert_eq!(text, "/note example");
            assert_eq!(error.contains("不再是写下时的那个技能"), !goes, "{error}");
        }
    }
    // Not every session has skills, and one without them says so. Only the line
    // for one is not sent then. Any other error says nothing about the name.
    let absent = "skills/list · skill registry is absent: neither this session's agent preset \
                  nor the host composition mounts @deepseek-ai/dsh-skill";
    for (reason, known, goes) in [
        (absent, true, true),
        (absent, false, true),
        ("timeout", true, false),
        ("timeout", false, true),
    ] {
        for (picked, early, outdated) in [
            (false, false, false),
            (false, true, true),
            (true, false, true),
            (true, true, false),
        ] {
            if picked && !known {
                continue;
            }
            let case = format!("{reason} {known} {picked} {early} {outdated}");
            let failed = || Err(anyhow::anyhow!("{reason}"));
            let (mut stage, jobs) = Stage::alone();
            if known {
                if outdated {
                    // The lists are read, and change again before they are here.
                    compose(&mut stage, "/");
                    commands_changed(&mut stage);
                    commands_changed(&mut stage);
                }
                give(&mut stage, "commands/list", Ok(json!([])));
                give(&mut stage, "skills/list", Ok(skill("a")));
                // It was known here before the user looked at another session.
                enter(&mut stage, "other");
                enter(&mut stage, "test");
            }
            let give = |stage: &mut Stage, method, list| {
                let epoch = stage.act(|app, _, _| app.epoch);
                stage.tell(Update::Response(method, epoch, list));
            };
            if picked {
                give(&mut stage, "commands/list", Ok(json!([])));
                give(&mut stage, "skills/list", Ok(skill("a")));
                pick_note(&mut stage);
                stage.write("example");
                commands_changed(&mut stage);
            } else {
                compose(&mut stage, "/src holds the code");
            }
            let written = composed(&mut stage).0;
            send(&mut stage);
            if early {
                give(&mut stage, "skills/list", failed());
            }
            assert!(messages(&jobs).is_empty(), "it can be a command");
            give(&mut stage, "commands/list", Ok(json!([])));
            // That a session has no skills has to be said only once.
            if !early || reason != absent {
                assert!(messages(&jobs).is_empty(), "{case}");
                give(&mut stage, "skills/list", failed());
            }
            let goes = goes && !picked;
            assert_eq!(messages(&jobs).len(), usize::from(goes), "{case}");
            let (text, _, error) = composed(&mut stage);
            assert_eq!(text, written, "{case}");
            let told = match (goes, reason == absent) {
                (true, _) => error.is_empty(),
                (false, true) => error.contains("不再是写下时的那个技能"),
                (false, false) => error.contains("无法读取技能列表") && error.contains(reason),
            };
            assert!(told, "{case}: {error}");
        }
    }
}

/// Its upload can take a while. What the name in the line stands for goes along,
/// to be compared after that.
#[test]
fn a_file_takes_along_what_its_line_is_for() {
    // With the request, if it is a command.
    let sent = |jobs: &Receiver<Job>| {
        let file = |job| match job {
            Job::Prompt(_, _, _, file, _) => Some((None, file.unwrap())),
            Job::Long(id, "commands/execute", _, file) => Some((Some(id), file.unwrap())),
            _ => None,
        };
        jobs.try_iter().find_map(file).unwrap()
    };
    let (mut stage, jobs) = Stage::alone();
    stage.tell(Update::Response("commands/list", 0, Ok(plan(PLAN))));
    stage.act(|app, w, cx| app.add_file(Attached::read("a.txt".into()), w, cx));
    let say = |stage: &mut Stage, text: &str| {
        compose(stage, text);
        send(stage);
    };
    // Nobody knows the skills here, so there is nothing to compare with.
    say(&mut stage, "/src holds the code");
    stage.tell(Update::Response(
        "skills/list",
        0,
        Err(anyhow::anyhow!("timeout")),
    ));
    assert_eq!(sent(&jobs).1.line, None);
    reply(&mut stage, false);
    skills(&mut stage, json!([]));
    let line = |text: &str, what| Some(Line::new(text.into(), what));
    for (text, what) in [
        ("/src holds the code", Some(What::Text)),
        ("/plan look", Some(What::Command(PLAN.into(), true))),
        ("look", None),
    ] {
        say(&mut stage, text);
        let (command, file) = sent(&jobs);
        assert_eq!(command.is_some(), text.starts_with("/plan"));
        assert_eq!(file.line, what.and_then(|what| line(text, what)), "{text}");
        if let Some(id) = command {
            let why = NotSent("「/plan」变了，未发送".into());
            stage.tell(Update::Long(id, "commands/execute", Err(why.into())));
            let (text, file, error) = composed(&mut stage);
            assert_eq!((&*text, &*file), ("/plan look", "a.txt"));
            assert_eq!(error, "「/plan」变了，未发送", "it did not run");
        } else {
            reply(&mut stage, false);
        }
    }
}

/// A plugin can also add a command with that name. A message is not run by
/// being sent again.
#[test]
fn a_message_is_not_run_when_it_is_sent_again() {
    let (mut stage, jobs) = Stage::alone();
    stage.tell(Update::Response("commands/list", 0, Ok(json!([]))));
    skills(&mut stage, json!([]));
    compose(&mut stage, LINE);
    send(&mut stage);
    reply(&mut stage, false);
    assert_eq!(messages(&jobs).len(), 1);
    commands_changed(&mut stage);
    for _ in 0..2 {
        send(&mut stage);
        commands(&mut stage);
        assert!(messages(&jobs).is_empty());
        let (text, _, error) = composed(&mut stage);
        assert_eq!(text, LINE);
        assert!(error.contains("消息未发送"), "{error}");
    }
    // Only when the name is written again, it is that of the command.
    compose(&mut stage, "/goal more");
    send(&mut stage);
    assert!(executed(&jobs).is_empty());
    compose(&mut stage, "");
    stage.act(|app, w, cx| app.composer.update(cx, |input, cx| input.focus(w, cx)));
    stage.write("/goal more");
    send(&mut stage);
    assert_eq!(executed(&jobs).remove(0).2, "/goal more");
}

/// The user chose a file and sends the draft before it is read. Nothing goes
/// out until then, and never the file that it replaced.
#[test]
fn a_draft_waits_for_the_file_that_was_chosen() {
    let folder = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    std::fs::create_dir(&folder).unwrap();
    for name in ["old.txt", "new.txt"] {
        std::fs::write(folder.join(name), name).unwrap();
    }
    let went = |jobs: &Receiver<Job>| {
        let file = |job| match job {
            Job::Prompt(_, _, _, file, _) => Some(file.unwrap()),
            Job::Long(_, "commands/execute", _, file) => Some(file.unwrap()),
            _ => None,
        };
        jobs.try_iter().filter_map(file).collect::<Vec<_>>()
    };
    for (text, name) in [
        ("hello", "new.txt"),
        (LINE, "new.txt"),
        ("hello", "missing.txt"),
    ] {
        let (mut stage, jobs) = Stage::alone();
        commands(&mut stage);
        compose(&mut stage, text);
        stage.act(|app, w, cx| {
            app.add_file(Attached::read(folder.join("old.txt")), w, cx);
        });
        stage.poke(|app, w, cx| {
            app.file_chosen(folder.join(name), app.epoch, app.switched, w, cx);
        });
        assert!(stage.shows(&format!("text 正在读取「{name}」…")));
        assert!(!stage.shows("text old.txt"));
        // What goes on in the background is done only after this.
        send(&mut stage);
        assert!(went(&jobs).is_empty(), "{name} was not read yet");
        let kept = (text.to_owned(), name.to_owned(), String::new());
        assert_eq!(composed(&mut stage), kept);
        assert!(stage.shows(&format!("text {name}")));
        send(&mut stage);
        let sent = went(&jobs);
        assert_eq!((sent.len(), sent[0].name()), (1, name.to_owned()));
        // One that cannot be read says so when it is sent.
        let whole = (name != "missing.txt").then_some(name.as_bytes());
        assert_eq!(sent[0].content.as_deref().ok(), whole);
    }
    std::fs::remove_dir_all(&folder).unwrap();
}

/// A file is read in the background. By then, the composer can hold another
/// draft, or the one of another session.
#[test]
fn a_file_goes_to_the_draft_that_it_was_chosen_for() {
    let answered = |stage: &mut Stage| {
        stage.tell(question("e", "", "?"));
        stage.act(|app, _, _| app.desk.asks[0].write("typed"));
        let ended = json!({"type":"cancel","eventId":"e"});
        stage.tell(Update::Interaction(ended));
    };
    let shown = |stage: &mut Stage, draft: (&str, &str), reading| {
        let (text, file, _) = composed(stage);
        assert_eq!((&*text, &*file), draft);
        let file = stage.act(|app, _, _| app.attachment.clone());
        assert_eq!(file.is_some_and(|file| file.reading), reading);
    };
    let switch = |stage: &mut Stage| stage.click("switch-draft");
    let leave = |stage: &mut Stage| enter(stage, "other");
    let back = |stage: &mut Stage| enter(stage, "test");
    let late = "late.txt";
    type Step<'a> = &'a dyn Fn(&mut Stage);
    type Way<'a> = (&'a str, Step<'a>, (&'a str, &'a str), Step<'a>);
    let ways: [Way; 5] = [
        ("next", &|_| (), ("next", late), &|_| ()),
        ("next", &switch, (LINE, "a.txt"), &switch),
        ("next", &leave, ("", ""), &back),
        ("next", &reconnect, ("next", late), &back),
        // The text is another draft then, and the file stays in this one.
        ("", &answered, ("", late), &|_| ()),
    ];
    for (next, away, meanwhile, back) in ways {
        let (mut stage, jobs) = Stage::alone();
        commands(&mut stage);
        let id = run(&mut stage, &jobs, LINE, "a.txt");
        compose(&mut stage, next);
        end(&mut stage, &id, Some(Err(anyhow::anyhow!("timeout"))));
        let chosen = Attached::chosen(late.into());
        stage.act(|app, w, cx| app.add_file(chosen.clone(), w, cx));
        away(&mut stage);
        shown(&mut stage, meanwhile, meanwhile.1 == late);
        stage.act(|app, _, cx| app.file_read(chosen.load(), cx));
        shown(&mut stage, meanwhile, false);
        back(&mut stage);
        shown(&mut stage, (next, late), false);
    }
    // A command can fail after the file was chosen. Its own comes back beside.
    for next in [LINE, "next"] {
        let (mut stage, jobs) = Stage::alone();
        commands(&mut stage);
        let id = run(&mut stage, &jobs, LINE, "a.txt");
        compose(&mut stage, next);
        let chosen = Attached::chosen(late.into());
        stage.act(|app, w, cx| app.add_file(chosen.clone(), w, cx));
        end(&mut stage, &id, Some(Err(anyhow::anyhow!("timeout"))));
        stage.act(|app, _, cx| app.file_read(chosen.load(), cx));
        shown(&mut stage, (next, late), false);
        assert!(hint(&mut stage).contains("timeout"));
        switch(&mut stage);
        shown(&mut stage, (LINE, "a.txt"), false);
    }
}

/// A large file takes longer to read than a small one that was chosen later.
#[test]
fn the_last_choice_of_a_file_stays() {
    let (mut stage, _jobs) = Stage::alone();
    let choose = |stage: &mut Stage, name: &str| {
        let file = Attached::chosen(name.into());
        stage.act(|app, w, cx| app.add_file(file.clone(), w, cx));
        file
    };
    let read = |stage: &mut Stage, file: Attached| {
        stage.act(|app, _, cx| app.file_read(file.load(), cx));
        let file = stage.act(|app, _, _| app.attachment.clone());
        file.map(|file| (file.name(), file.reading))
    };
    let new = |reading| Some(("new".to_owned(), reading));
    let (old, last) = (choose(&mut stage, "old"), choose(&mut stage, "new"));
    assert_eq!(read(&mut stage, old), new(true));
    assert_eq!(read(&mut stage, last), new(false));
    let (old, last) = (choose(&mut stage, "old"), choose(&mut stage, "new"));
    assert_eq!(read(&mut stage, last), new(false));
    assert_eq!(read(&mut stage, old), new(false));
    // Without a file, there is also nothing to wait for. A draft that is kept
    // for later has its own.
    stage.act(|app, _, _| {
        let file = Some(Attached::read("kept".into()));
        let draft = Draft {
            file,
            ..Default::default()
        };
        app.drafts.save("test", draft);
    });
    let late = choose(&mut stage, "late");
    stage.click("remove-file");
    assert_eq!(read(&mut stage, late), None, "it was taken out");
    let kept = stage.act(|app, _, _| app.drafts.restore("test").file);
    assert_eq!(kept.unwrap().name(), "kept");
    // A dialog can still be open for a draft that is gone.
    choose(&mut stage, "chosen");
    stage.act(|app, w, cx| {
        app.file_chosen("other".into(), app.epoch, app.switched + 1, w, cx);
    });
    let (_, file, error) = composed(&mut stage);
    assert_eq!(file, "chosen");
    assert!(error.contains("没有添加「other」"));
    // So can the connection, or the session. Nothing else tells the user that
    // the file is missing.
    for (session, file) in [("test", "chosen"), ("other", "")] {
        let (epoch, draft) = stage.act(|app, _, _| (app.epoch, app.switched));
        reconnect(&mut stage);
        enter(&mut stage, session);
        stage.act(|app, w, cx| app.file_chosen("late".into(), epoch, draft, w, cx));
        let (_, kept, error) = composed(&mut stage);
        assert_eq!(kept, file);
        assert!(error.contains("没有添加「late」"), "{error}");
    }
}

/// What is being sent must not change, and neither must its settings.
#[test]
fn drafts_are_not_switched_while_something_is_sent() {
    let (mut stage, jobs) = Stage::alone();
    commands(&mut stage);
    let id = run(&mut stage, &jobs, LINE, "");
    compose(&mut stage, "next");
    end(&mut stage, &id, Some(Err(anyhow::anyhow!("timeout"))));
    let option = "permissionPresets/set";
    for method in [option, "session/prompt"] {
        assert!(stage.shows("switch-draft"), "before {method}");
        stage.act(|app, w, cx| match method {
            "session/prompt" => app.send(w, cx),
            _ => app.change_option(method, json!({}), cx),
        });
        assert!(!stage.shows("switch-draft"), "during {method}");
        stage.act(|app, w, cx| app.switch_draft(w, cx));
        assert_eq!(composed(&mut stage).0, "next");
        stage.tell(Update::Response(method, 0, Ok(json!({}))));
    }
    assert!(stage.shows("switch-draft"));
    // Nothing is on its way any more, so nothing is unknown.
    stage.act(|app, _, cx| app.offline("测试".into(), cx));
    assert_eq!(composed(&mut stage).2, "测试");
}

/// An edited line is another line.
#[test]
fn a_reason_stays_until_the_line_is_edited() {
    let (mut stage, jobs) = Stage::alone();
    commands(&mut stage);
    let id = run(&mut stage, &jobs, LINE, "");
    let refused = json!({"result":{"kind":"error","text":"refused"}});
    end(&mut stage, &id, Some(Ok(refused)));
    let error = |stage: &mut Stage| {
        enter(stage, "other");
        assert_eq!(composed(stage).2, "");
        enter(stage, "test");
        composed(stage).2
    };
    assert_eq!(error(&mut stage), "refused");
    assert_eq!(error(&mut stage), "refused", "it was only said once");
    stage.act(|app, w, cx| app.composer.update(cx, |input, cx| input.focus(w, cx)));
    stage.write("!");
    assert_eq!(composed(&mut stage).2, "refused", "the user reads it");
    assert_eq!(error(&mut stage), "");
    // So is one that is sent again.
    commands(&mut stage);
    let id = run(&mut stage, &jobs, LINE, "");
    end(&mut stage, &id, Some(Err(anyhow::anyhow!("timeout"))));
    assert!(error(&mut stage).contains("timeout"));
    commands(&mut stage);
    run(&mut stage, &jobs, LINE, "");
    assert_eq!(error(&mut stage), "", "nobody knows yet how it ends");
}

/// Leaving plan mode puts a notice for the model into the queue.
#[test]
fn only_messages_are_counted_as_queued() {
    let (mut stage, _jobs) = Stage::alone();
    let queue = json!([{"placement":"context"},{"placement":"queued"},{"placement":"steering"}]);
    stage.tell(Update::State(0, json!({"running":true,"queue":queue})));
    assert_eq!(stage.act(|app, _, _| app.queue), 2);
}

/// The snapshot and later changes come from two streams, in any order.
#[test]
fn plugin_state_only_moves_forward() {
    let (mut stage, _jobs) = Stage::alone();
    let state = |stage: &mut Stage| stage.act(|app, _, _| (app.planning, app.desk.asks.len()));
    let snapshot = |stage: &mut Stage, seq: u64, plan: bool| {
        let model = json!({"asOf":seq,"plan":{"active":plan},"actionCards":null,
            "userQuestions":continued(&[("a", "?")])});
        stage.tell(Update::Snapshot(0, Default::default(), model));
    };
    let on = json!({"plan":{"active":true}});
    stage.tell(Update::Projections(0, 11, on));
    snapshot(&mut stage, 10, false);
    assert_eq!(
        state(&mut stage),
        (true, 1),
        "what did not change is still read"
    );
    snapshot(&mut stage, 12, false);
    assert_eq!(state(&mut stage), (false, 1));
    // Null means that the plugin is gone, a missing key means no change.
    stage.tell(Update::Projections(0, 13, json!({"plan":{"active":true}})));
    assert_eq!(state(&mut stage), (true, 1));
    let gone = json!({"plan":null,"userQuestions":null});
    stage.tell(Update::Projections(0, 14, gone));
    assert_eq!(state(&mut stage), (false, 0));
}

/// Another session counts its records from the start.
#[test]
fn plugin_state_starts_over_with_a_session() {
    let (mut stage, _jobs) = Stage::alone();
    let on = || json!({"plan":{"active":true}});
    stage.tell(Update::Projections(0, 900, on()));
    let epoch = stage.act(|app, w, cx| {
        app.select("other".into(), w, cx);
        assert!(!app.planning);
        app.epoch
    });
    stage.tell(Update::Projections(epoch, 3, on()));
    assert!(stage.act(|app, _, _| app.planning));
}

/// The Harness does not say that a plugin took its state away.
#[test]
fn plugin_state_is_read_again_after_a_change() {
    let (mut stage, jobs) = Stage::alone();
    let state = json!({"plan":{"active":true},"userQuestions":continued(&[("a", "?")])});
    stage.tell(Update::Projections(0, 9, state));
    let changed = json!({"type":"emit","event":"plugin-manager/changed","args":[]});
    stage.tell(Update::Interaction(changed));
    let read = jobs.try_iter().find_map(|job| match job {
        Job::Long(id, "session/projections", args, _) => Some((id, args)),
        _ => None,
    });
    let (id, args) = read.unwrap();
    assert_eq!(args["request"]["sessionId"], "test");
    let left = || Ok(json!({"asOf":9,"plan":null,"actionCards":null,"userQuestions":null}));
    let state = |stage: &mut Stage| stage.act(|app, _, _| (app.planning, app.desk.asks.len()));
    stage.tell(Update::Long("other".into(), "session/projections", left()));
    assert_eq!(
        state(&mut stage),
        (true, 1),
        "it was read for another session"
    );
    stage.tell(Update::Long(id, "session/projections", left()));
    assert_eq!(state(&mut stage), (false, 0));
}

/// Reads run side by side. For the same record, the one that was asked for
/// last is the newest.
#[test]
fn the_latest_read_of_plugin_state_counts() {
    let (mut stage, jobs) = Stage::alone();
    let ask = |stage: &mut Stage| {
        let changed = json!({"type":"emit","event":"plugin-manager/changed","args":[]});
        stage.tell(Update::Interaction(changed));
        let read = jobs.try_iter().find_map(|job| match job {
            Job::Long(id, "session/projections", ..) => Some(id),
            _ => None,
        });
        read.unwrap()
    };
    let plan = |on: bool| {
        if on {
            json!({"active":true})
        } else {
            Value::Null
        }
    };
    let answer = |stage: &mut Stage, id: String, seq: u64, on: bool| {
        let state = Ok(json!({"asOf":seq,"plan":plan(on)}));
        stage.tell(Update::Long(id, "session/projections", state));
        stage.act(|app, _, _| app.planning)
    };
    for last in [false, true] {
        let (first, second) = (ask(&mut stage), ask(&mut stage));
        assert_eq!(answer(&mut stage, second, 9, last), last);
        assert_eq!(answer(&mut stage, first, 9, !last), last, "it is older");
        let (first, second) = (ask(&mut stage), ask(&mut stage));
        answer(&mut stage, first, 9, !last);
        assert_eq!(answer(&mut stage, second, 9, last), last);
    }
    // What a stream still has is older, unless it has another record.
    for (seq, on) in [(9, true), (10, false)] {
        let state = json!({"asOf":seq,"plan":plan(false)});
        stage.tell(Update::Projections(0, seq, state.clone()));
        assert_eq!(stage.act(|app, _, _| app.planning), on);
        stage.tell(Update::Snapshot(0, Default::default(), state));
        assert_eq!(stage.act(|app, _, _| app.planning), on);
    }
    // The first request can have been answered last.
    let (first, second) = (ask(&mut stage), ask(&mut stage));
    assert!(!answer(&mut stage, second, 10, false));
    assert!(answer(&mut stage, first, 11, true));
    // A session that was left is read anew.
    let old = ask(&mut stage);
    enter(&mut stage, "other");
    let epoch = stage.act(|app, w, cx| {
        app.select("test".into(), w, cx);
        app.epoch
    });
    assert!(!answer(&mut stage, old, 11, true));
    let now = json!({"asOf":11,"plan":plan(true)});
    stage.tell(Update::Snapshot(epoch, Default::default(), now));
    assert!(stage.act(|app, _, _| app.planning));
}

/// Compaction can rewrite an old reply while a new one arrives.
#[test]
fn a_replacement_leaves_the_current_reply_alone() {
    let (mut stage, _jobs) = Stage::alone();
    let chunk = json!({"type":"chunk","chunk":{"type":"text-delta","text":"正在写"}});
    stage.tell(Update::Delta(0, chunk));
    let shown = |stage: &mut Stage| {
        stage.act(|app, _, _| app.timeline.rows.iter().any(|row| row.body == "正在写"))
    };
    assert!(shown(&mut stage));
    let kind = "assistant/message";
    let old = json!({"turn":1,"message":{"content":[{"type":"text","text":"旧"}]}});
    let mut event = json!({"seq":900_001,"time":1,"type":kind,"data":old});
    event["surfaceOp"] = json!({"op":"replace","startSeq":5,"endSeq":5});
    let update = |event: &Value| {
        let seq = event["seq"].as_u64().unwrap();
        Update::Event(0, seq, kind.into(), Batch::read(event), Value::Null)
    };
    stage.tell(update(&event));
    assert!(shown(&mut stage));
    event["seq"] = json!(900_002);
    event.as_object_mut().unwrap().remove("surfaceOp");
    stage.tell(update(&event));
    assert!(!shown(&mut stage), "this is the reply itself");
}

/// The page of a call shows the schema that it was made with, as soon as the
/// history has it.
#[test]
fn the_schema_page_follows_the_history() {
    let (mut stage, _jobs) = Stage::alone();
    let header = |seq: u64, version: &str| {
        let tools = json!([{"name":"bash","about":version}]);
        json!({"event":{"seq":seq,"type":"request/header","data":{"header":{"tools":tools}}}})
    };
    let call = json!({"turn":90,"step":1,"callId":"a","name":"bash","arguments":"{}"});
    stage.tell(record(900_001, "tool/call", call));
    stage.act(|app, w, cx| app.show_in_trace(&"a".into(), w, cx));
    stage.click("tab-schema");
    let shown = |stage: &mut Stage| {
        stage.shows("");
        stage.act(|app, _, _| app.ledger.inspected())
    };
    assert!(shown(&mut stage).contains("不可用"));
    // An older page with the definition, and then a newer definition.
    let older = json!({"records":[header(0, "old")]});
    let older = crate::timeline::Page::read(&older);
    load_older(&mut stage, 0, older);
    assert!(shown(&mut stage).contains("old"));
    let newer = &header(900_002, "new")["event"];
    let batch = Batch::read(newer);
    stage.tell(Update::Event(
        0,
        900_002,
        "request/header".into(),
        batch,
        Value::Null,
    ));
    assert!(shown(&mut stage).contains("old"));
}

const PLAN: &str = "@deepseek-ai/dsh-plan-mode";
/// The session is in plan mode, and some plugin has the command of that name.
fn planning(stage: &mut Stage, plugin: &str) {
    stage.tell(Update::Projections(0, 11, json!({"plan":{"active":true}})));
    stage.tell(Update::Response("commands/list", 0, Ok(plan(plugin))));
}
fn plan(plugin: &str) -> Value {
    let input = json!({"attachments":true});
    json!([{"name":"compact"},{"name":"plan","definitionId":plugin,"input":input}])
}

/// A button runs a command as well, by a name that another plugin can have.
#[test]
fn only_the_plan_command_itself_leaves_plan_mode() {
    let own = || Ok(plan(PLAN));
    let other = "「/plan」现在是另一个插件的指令";
    for (list, outcome) in [
        (own(), ""),
        (Ok(plan("other/plan")), other),
        (Ok(json!([{"name":"plan"}])), other),
        (Ok(json!([{"name":"compact"}])), "当前会话没有「/plan」指令"),
        (Err(anyhow::anyhow!("timeout")), "timeout"),
    ] {
        for known in [false, true] {
            let (mut stage, jobs) = Stage::alone();
            let blocked = |stage: &mut Stage| stage.act(|app, _, _| app.blocked());
            stage.tell(Update::Projections(0, 11, json!({"plan":{"active":true}})));
            if known {
                // Once it changed, what was known before no longer counts.
                stage.tell(Update::Response("commands/list", 0, own()));
                commands_changed(&mut stage);
            }
            requests(&jobs);
            stage.click("plan-mode");
            stage.click("plan-mode");
            // Nothing else is sent before it is clear what happens.
            assert!(blocked(&mut stage));
            let sent = requests(&jobs).into_iter().map(|(method, _)| method);
            assert_eq!(sent.collect::<Vec<_>>(), ["commands/list", "skills/list"]);
            let list = match &list {
                Ok(list) => Ok(list.clone()),
                Err(e) => Err(anyhow::anyhow!("{e}")),
            };
            // One that changed meanwhile does not count either.
            commands_changed(&mut stage);
            stage.tell(Update::Response("commands/list", 0, own()));
            assert!(executed(&jobs).is_empty());
            stage.tell(Update::Response("commands/list", 0, list));
            let sent = executed(&jobs);
            let error = composed(&mut stage).2;
            assert!(stage.shows("plan-mode"));
            if outcome.is_empty() {
                let [(id, session, line, file)] = &sent[..] else {
                    panic!("{sent:?}");
                };
                assert_eq!((&**session, &**line, &**file), ("test", "/plan off", ""));
                assert_eq!(error, "");
                assert!(blocked(&mut stage));
                end(
                    &mut stage,
                    id,
                    Some(Ok(json!({"result":{"kind":"success"}}))),
                );
            } else {
                assert_eq!(sent, []);
                let told = error.contains(outcome) && error.contains("计划模式未关闭");
                assert!(told, "{error}");
                assert!(!blocked(&mut stage));
                // Only what is said about the draft stays for the next try.
                commands_changed(&mut stage);
                for note in ["", "about the draft"] {
                    if !note.is_empty() {
                        stage.act(|app, _, _| {
                            app.failed.note = note.into();
                            app.error = note.into();
                        });
                    }
                    stage.click("plan-mode");
                    assert_eq!(composed(&mut stage).2, note);
                }
                stage.tell(Update::Response("commands/list", 0, own()));
                let id = &executed(&jobs)[0].0;
                end(
                    &mut stage,
                    id,
                    Some(Ok(json!({"result":{"kind":"success"}}))),
                );
            }
            assert!(!blocked(&mut stage));
        }
    }
}

/// What the button asks for is over with its session or its connection.
#[test]
fn a_plan_button_does_nothing_for_another_session() {
    let on = || json!({"plan":{"active":true}});
    for away in [false, true] {
        let (mut stage, jobs) = Stage::alone();
        stage.tell(Update::Projections(0, 11, on()));
        stage.click("plan-mode");
        let epoch = match away {
            true => {
                enter(&mut stage, "other");
                stage.act(|app, _, _| app.epoch)
            }
            false => {
                stage.tell(Update::Disconnected(0, "closed".into()));
                0
            }
        };
        // A file can be taken away again, and a draft brought back.
        assert!(!stage.act(|app, _, _| app.sending()));
        stage.tell(Update::Response("commands/list", epoch, Ok(plan(PLAN))));
        assert_eq!(executed(&jobs), []);
    }
    // Without a connection, it does not wait for a list.
    let (mut stage, _jobs) = Stage::alone();
    stage.tell(Update::Projections(0, 11, on()));
    stage.act(|app, _, _| app.jobs = None);
    stage.click("plan-mode");
    assert_eq!(composed(&mut stage).2, "未连接 Harness，计划模式未关闭");
    // The button was pressed for the session that was on screen then.
    for held in [false, true] {
        let (mut stage, jobs) = Stage::alone();
        planning(&mut stage, PLAN);
        let at = stage.place("plan-mode").center();
        let other = move |app: &mut Desktop, w: &mut Window, cx: &mut Context<Desktop>| {
            app.select("other".into(), w, cx);
            let (epoch, state) = (app.epoch, json!({"asOf":0,"plan":{"active":true}}));
            app.apply(Update::Snapshot(epoch, Default::default(), state), w, cx);
            let list = Update::Response("commands/list", epoch, Ok(plan(PLAN)));
            app.apply(list, w, cx);
        };
        if held {
            stage.press_at(at);
            stage.act(other);
            assert_eq!(stage.place("plan-mode").center(), at);
            stage.release_at(at);
        } else {
            stage.early_click_at(at, other);
        }
        assert_eq!(executed(&jobs), []);
        stage.click("plan-mode");
        assert_eq!(executed(&jobs)[0].1, "other");
    }
}

/// The next message must not run in a mode that was just switched off.
#[test]
fn leaving_plan_mode_comes_before_the_next_message() {
    let (mut stage, jobs) = Stage::alone();
    planning(&mut stage, PLAN);
    stage.click("plan-mode");
    let off = jobs.try_iter().find_map(|job| match job {
        Job::Long(id, "commands/execute", args, _) => Some((id, args["line"].clone())),
        _ => None,
    });
    let (id, line) = off.unwrap();
    assert_eq!(line, "/plan off");
    let blocked = |stage: &mut Stage| stage.act(|app, _, _| app.blocked());
    assert!(blocked(&mut stage));
    let done = Ok(json!({"result":{"kind":"success"}}));
    stage.tell(Update::Long(id, "commands/execute", done));
    assert!(!blocked(&mut stage));
}

trait Pretty {
    fn pretty(&self) -> String;
}
impl Pretty for Value {
    fn pretty(&self) -> String {
        serde_json::to_string_pretty(self).unwrap()
    }
}

/// The user goes on in the composer.
fn focus(stage: &mut Stage) {
    stage.act(|app, w, cx| app.composer.update(cx, |input, cx| input.focus(w, cx)));
    stage.draw();
}

/// The menu does not close under the user when the commands are read again.
/// What they take from it is only sent if it is still there.
#[test]
fn the_menu_stays_while_the_commands_are_read_again() {
    let list = |stage: &mut Stage, names: &[&str]| {
        let list = names.iter().map(|name| json!({"name":name}));
        let list = Ok(list.collect());
        stage.tell(Update::Response("commands/list", 0, list));
        skills(stage, json!([]));
    };
    for names in [&["compact"][..], &["compact", "copy"]] {
        let (mut stage, jobs) = Stage::alone();
        list(&mut stage, &["compact", "copy"]);
        focus(&mut stage);
        stage.write("/co");
        stage.key("down");
        for _ in 0..2 {
            commands_changed(&mut stage);
            assert!(stage.shows("highlight-copy") && stage.shows("slash-compact"));
        }
        stage.key("enter");
        assert!(executed(&jobs).is_empty(), "it may be gone");
        // The change came after the first list was asked for.
        list(&mut stage, &["compact", "copy"]);
        assert!(executed(&jobs).is_empty(), "the list is out of date");
        list(&mut stage, names);
        let sent = executed(&jobs);
        if names.contains(&"copy") {
            assert_eq!(sent[0].2, "/copy");
        } else {
            assert!(sent.is_empty());
            let (text, _, error) = composed(&mut stage);
            assert!(text == "/copy" && error.contains("没有这条指令"), "{error}");
        }
    }
    // When nobody looks at the menu, it opens with the commands of now.
    let (mut stage, _jobs) = Stage::alone();
    list(&mut stage, &["compact"]);
    commands_changed(&mut stage);
    focus(&mut stage);
    stage.write("/co");
    assert!(!stage.shows("slash-compact"));
    list(&mut stage, &["copy"]);
    assert!(stage.shows("highlight-copy"));
}

/// News can arrive right before a key. The key is still for what was on
/// screen, and does nothing when that has changed.
#[test]
fn a_key_is_for_the_menu_that_is_on_screen() {
    let list = |names: &[&str]| {
        // "copy2" is another command that is called "copy".
        let list = names.iter().map(|id| {
            let name = id.trim_end_matches('2');
            json!({"name":name,"definitionId":id})
        });
        Update::Response("commands/list", 0, Ok(list.collect()))
    };
    let sent = |jobs: &Receiver<Job>| {
        let lines = jobs.try_iter().filter_map(|job| match job {
            Job::Long(_, "commands/execute", args, _) => args["line"].as_str().map(str::to_owned),
            // A test also writes the key into the text.
            Job::Prompt(_, _, text, ..) => Some(format!("message {}", text.trim())),
            _ => None,
        });
        lines.collect::<Vec<_>>()
    };
    let mac = cfg!(target_os = "macos");
    let secondary = if mac { "cmd-enter" } else { "ctrl-enter" };
    let (none, nothing) = (&[][..], &[][..]);
    for (before, now, early, later) in [
        // The highlighted command is gone, or not the same any more.
        (&["compact", "copy"][..], &["compact"][..], nothing, nothing),
        (
            &["compact", "copy"],
            &["compact", "copy2"],
            nothing,
            nothing,
        ),
        // The menu is gone, or only there by now.
        (&["compact", "copy"], none, nothing, &["message /co"]),
        (none, &["compact"], nothing, &["/compact"]),
        // Only the others changed.
        (&["compact", "copy"], &["code", "copy"], &["/copy"], nothing),
    ] {
        for key in ["enter", secondary, "tab"] {
            let (mut stage, jobs) = Stage::alone();
            stage.tell(list(before));
            focus(&mut stage);
            stage.write("/co");
            stage.key("down");
            stage.draw();
            stage.hear(Update::Interaction(
                json!({"type":"emit","event":"commands/change","args":[]}),
            ));
            stage.hear(list(now));
            let skills = Ok(json!({"skills":[]}));
            stage.hear(Update::Response("skills/list", 0, skills));
            stage.early_key(key);
            if !early.is_empty() && key != "enter" {
                continue;
            }
            assert_eq!(sent(&jobs), early, "{key} for {now:?}");
            if early.is_empty() {
                assert_eq!(composed(&mut stage).0, "/co", "{key} for {now:?}");
            }
            if key == "enter" {
                stage.key(key);
                assert_eq!(sent(&jobs), later, "{now:?}");
            }
        }
    }
}

/// The same for everything else that Enter is for.
#[test]
fn enter_is_for_what_is_on_screen() {
    // A text that comes back while the composer is empty.
    let (mut stage, jobs) = Stage::alone();
    stage.tell(question("a", "1", "first"));
    stage.act(|app, _, _| app.desk.asks[0].write("typed"));
    stage.click("fold-ask");
    focus(&mut stage);
    stage.hear(Update::Interaction(json!({"type":"cancel","eventId":"a"})));
    let text = composed(&mut stage).0;
    assert!(text.contains("typed"));
    stage.early_key("enter");
    assert!(messages(&jobs).is_empty());
    stage.key("enter");
    assert_eq!(messages(&jobs)[0].0.trim(), text);
    // The folder of a new session. A removed folder keeps the draft; the user
    // has to choose another one before it can be sent.
    let (mut stage, jobs) = Stage::alone();
    home(&mut stage);
    let other = json!({"type":"upsert","workspace":{"workspaceId":"other"}});
    stage.tell(Update::Workspace(other));
    compose(&mut stage, "hello");
    focus(&mut stage);
    let folders = || {
        let begun = jobs.try_iter().filter_map(|job| match job {
            Job::Begin(_, request, ..) => Some(request["workspaceId"].clone()),
            _ => None,
        });
        begun.collect::<Vec<_>>()
    };
    let gone = json!({"type":"remove","workspaceId":"w"});
    stage.hear(Update::Workspace(gone));
    stage.early_key("enter");
    assert!(folders().is_empty());
    stage.key("enter");
    assert!(folders().is_empty());
    stage.act(|app, _, _| {
        assert_eq!(app.error, crate::workspace::RESELECT);
        assert!(app.registry.select("other"));
        app.error.clear();
    });
    stage.key("enter");
    assert_eq!(folders(), ["other"]);
    // The file that goes along, once it is read.
    let (mut stage, jobs) = Stage::alone();
    compose(&mut stage, "hello");
    focus(&mut stage);
    stage.act(|app, w, cx| app.add_file(Attached::chosen("Cargo.toml".into()), w, cx));
    stage.draw();
    stage.poke(|app, _, cx| app.file_read(app.attachment.clone().unwrap().load(), cx));
    stage.early_key("enter");
    assert!(messages(&jobs).is_empty());
    stage.key("enter");
    assert_eq!(messages(&jobs).len(), 1);
    // The next step of a question, where a choice is already selected.
    for early in [true, false] {
        let (mut stage, jobs) = Stage::alone();
        let steps = [choices("one"), choices("two")];
        let steps: Vec<_> = steps.iter().map(|step| step[0].clone()).collect();
        stage.tell(Update::Interaction(
            json!({"type":"waterfall","event":"user-questions/request","eventId":"a",
            "agentId":"test","request":{"questions":steps}}),
        ));
        stage.click("answer-text");
        stage.key("enter");
        assert_eq!(asked(&mut stage).unwrap().0, "two");
        if !early {
            stage.draw();
        }
        stage.early_key("enter");
        assert_eq!(answers(&jobs).is_empty(), early);
    }
    // The content of a request, which comes from another stream.
    let (mut stage, jobs) = Stage::alone();
    stage.tell(placed(request("a", "c", "bash"), 900_002));
    stage.click("approval");
    next(&mut stage, runs("bash", "ls"));
    let (kind, data) = asks("q", "c", "bash");
    stage.hear(record(900_002, kind, data));
    stage.early_key("enter");
    assert!(requests(&jobs).is_empty());
    stage.key("enter");
    assert_eq!(requests(&jobs)[0].1["outcome"]["value"], "allowed-once");
}

/// The button is for the same as Enter. News can come while it is held, or
/// right in front of the click.
#[test]
fn a_click_sends_what_is_on_screen() {
    let sends = |jobs: &Receiver<Job>| {
        let send = |job: &Job| matches!(job, Job::Begin(..) | Job::Prompt(..));
        jobs.try_iter().filter(send).count()
    };
    for (folder, held) in [(true, true), (true, false), (false, true), (false, false)] {
        let (mut stage, jobs) = Stage::alone();
        let news = if folder {
            home(&mut stage);
            let other = json!({"type":"upsert","workspace":{"workspaceId":"other"}});
            stage.tell(Update::Workspace(other));
            compose(&mut stage, "hello");
            Update::Workspace(json!({"type":"remove","workspaceId":"w"}))
        } else {
            // What was written for a question that ends comes back.
            stage.tell(question("a", "1", "first"));
            stage.act(|app, _, _| app.desk.asks[0].write("typed"));
            stage.click("fold-ask");
            Update::Interaction(json!({"type":"cancel","eventId":"a"}))
        };
        let at = stage.place("send").center();
        if held {
            stage.press_at(at);
            stage.tell(news);
            stage.release_at(at);
        } else {
            stage.early_click_at(at, |app, w, cx| {
                app.apply(news, w, cx);
            });
        }
        assert_eq!(sends(&jobs), 0, "{folder} {held}");
        stage.click("send");
        if folder {
            assert_eq!(sends(&jobs), 0, "{folder} {held}");
        } else {
            assert_eq!(sends(&jobs), 1, "{folder} {held}");
        }
    }
}

/// The next question comes up under the pointer. Nobody has read it when a
/// double click ends, or when a click comes before it is drawn.
#[test]
fn a_click_answers_the_question_on_screen() {
    let (mut stage, _jobs) = Stage::alone();
    let steps = ["one", "two", "three"].map(|text| choices(text)[0].clone());
    stage.tell(Update::Interaction(
        json!({"type":"waterfall","event":"user-questions/request","eventId":"a",
        "agentId":"test","request":{"questions":steps}}),
    ));
    let answers = |stage: &mut Stage| {
        stage.act(|app, _, _| {
            let drafts = app.desk.asks[0].drafts.iter();
            drafts
                .map(|draft| draft.selected.clone())
                .collect::<Vec<_>>()
        })
    };
    let at = stage.place("choice-1").center();
    stage.click_at(at);
    stage.click_again_at(at);
    assert_eq!(asked(&mut stage).unwrap().0, "two");
    assert_eq!(answers(&mut stage), [[1], [0], [0]]);
    stage.early_click_at(at, |app, w, cx| {
        app.desk.asks[0].go(1);
        app.sync_ask(w, cx);
    });
    assert_eq!(asked(&mut stage).unwrap().0, "three");
    assert_eq!(answers(&mut stage), [[1], [0], [0]]);
}

/// Rows move when a list changes, also while the button is held.
#[test]
fn a_press_on_one_row_is_no_click_on_the_next() {
    let (mut stage, jobs) = Stage::alone();
    let models = |names: &[&str]| -> Vec<(String, String)> {
        let models = names
            .iter()
            .map(|name| ("p".to_owned(), (*name).to_owned()));
        models.collect()
    };
    let chosen = || {
        let sent = requests(&jobs).into_iter();
        let sent = sent.filter(|(method, _)| *method == "session/selectModel");
        sent.map(|(_, args)| args["request"]["model"].clone())
            .collect::<Vec<_>>()
    };
    stage.act(|app, _, cx| {
        app.panel(crate::Panel::Models, cx);
        app.models = models(&["big", "small"]);
    });
    let at = stage.place("model-p/small").center();
    stage.press_at(at);
    stage.act(|app, _, _| app.models = models(&["new", "big", "small"]));
    stage.draw();
    stage.release_at(at);
    assert!(chosen().is_empty());
    stage.click("model-p/small");
    assert_eq!(chosen(), ["small"]);
    // The same in the sidebar, where a session moves up when it goes on.
    let (mut stage, _jobs) = Stage::alone();
    let sessions = |stage: &mut Stage, ids: &[&str]| {
        let items = ids.iter().map(|id| json!({"sessionId":id,"title":id}));
        let list = json!({"items":items.collect::<Vec<_>>()});
        stage.act(|app, _, _| app.registry.flat = true);
        stage.tell(Update::Response("session/list", 0, Ok(list)));
    };
    sessions(&mut stage, &["test", "a", "b"]);
    let at = stage.place("session-a").center();
    stage.press_at(at);
    sessions(&mut stage, &["test", "b", "a"]);
    stage.release_at(at);
    assert_eq!(stage.act(|app, _, _| app.session.clone()), "test");
    stage.click("session-a");
    assert_eq!(stage.act(|app, _, _| app.session.clone()), "a");
}

/// The warning can come up under the pointer.
#[test]
fn a_double_click_confirms_no_change_of_a_plugin() {
    let (mut stage, jobs) = Stage::alone();
    stage.act(|app, _, cx| {
        app.panel(crate::Panel::Settings, cx);
        app.confirm = Some(crate::Change {
            key: "demo".into(),
            enable: false,
            revision: None,
        });
    });
    let changed = || {
        let sent = requests(&jobs).into_iter();
        sent.filter(|(method, _)| *method == "pluginManager/setPluginEnabled")
            .count()
    };
    stage.click_again("apply");
    assert_eq!(changed(), 0);
    stage.click("apply");
    assert_eq!(changed(), 1);
}

/// Many tools draw a progress symbol over itself, in color.
#[test]
fn progress_symbols_before_chinese_text_can_be_drawn() {
    let (mut stage, _jobs) = Stage::alone();
    let drawn = ["⠋", "⠙", "✔"].map(|symbol| format!("\u{1b}[32m{symbol}\u{1b}[39m"));
    let output = drawn.join("\u{8}") + " 安装完成";
    stage.call("bash", json!({}), Some(&output));
    stage.act(|app, _, cx| app.reveal_call(&"c".into(), cx));
    stage.act(|app, _, _| app.list.scroll_to_end());
    assert!(stage.shows("call-body"));
}
