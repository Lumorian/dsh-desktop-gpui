use super::*;
use crate::timeline::Role;
#[test]
#[ignore = "run via tests/integration.py with an isolated home"]
fn live_harness() {
    let home = env::var("DSH_HOME").unwrap();
    assert_eq!(env::var("MOCK_DSH_KEY").unwrap(), "test");
    let host = Host::new(crate::instance::home().unwrap(), None);
    let result = std::panic::catch_unwind(|| {
        let url = host.launch().unwrap();
        let api = Api::connect(&url).unwrap();
        let other = Api::connect(&url).unwrap();
        assert!(
            api.rpc("session/list", json!({"_request":{}})).unwrap()["items"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        let id = api
            .rpc("session/create", json!({"request":{"cwd":home}}))
            .unwrap()["sessionId"]
            .clone();
        let models = api.rpc("models/catalog", json!({})).unwrap();
        assert!(
            models["groups"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["id"] == "local-test"),
            "{models}"
        );
        api.rpc(
            "session/selectModel",
            json!({"request":{"sessionId":id,"provider":"local-test","model":"echo"}}),
        )
        .unwrap();
        let marker = std::path::PathBuf::from(env::var_os("DSH_TEST_MARKER").unwrap());
        let loaded = || std::fs::read_to_string(&marker).unwrap().lines().count();
        let inventory = api.plugins().unwrap();
        let entries = inventory.as_array().unwrap();
        let find = |name: &str| entries.iter().find(|v| v["moduleName"] == name).unwrap();
        let probe = find("dsh-desktop-test-probe");
        assert_eq!(probe["web"], false);
        assert_eq!(probe["phase"], "active");
        assert_eq!(probe["writable"], true);
        assert!(loaded() > 0);
        for name in [
            "settings-models",
            "agent-preset",
            "permission-presets",
            "schedule",
            "workspace",
        ] {
            let plugin = find(&format!("@deepseek-ai/dsh-client-ui-{name}"));
            assert_eq!(plugin["web"], true, "{name}");
            assert_eq!(plugin["phase"], "active", "{name}");
        }
        assert!(entries.iter().any(|v| v["writable"] == false));
        eprintln!(
            "{} plugins, {} web entries, {} failed",
            entries.len(),
            entries.iter().filter(|v| v["web"] == true).count(),
            entries.iter().filter(|v| v["phase"] == "failed").count()
        );
        assert!(api.rpc("settings/describe", json!({})).unwrap()["namespaces"].is_array());
        let (tx, rx) = async_channel::bounded(64);
        let mut cancel = Cancel::default();
        let sid = s(&id).to_owned();
        let a = api.passive(&url, &cancel).unwrap();
        let (events, read) = async_channel::bounded(128);
        let interactive = api.clone();
        thread::spawn(move || {
            interactive.listen(
                0,
                "",
                PAGE,
                &mut Cancel::default(),
                &events,
                &Opened::default(),
            )
        });
        let mut ready = false;
        let mut registry = crate::workspace::Registry::default();
        while !ready || !registry.ready {
            match read.recv_blocking().unwrap() {
                Update::Interaction(v) if v["type"] == "ready" => ready = true,
                Update::Workspace(v) => {
                    registry.apply(v);
                }
                _ => (),
            }
        }
        let folder = api
            .rpc("workspace/create", json!({"request":{"path":home}}))
            .unwrap();
        assert!(folder["workspace"]["workspaceId"].is_string());
        let extra = std::path::Path::new(&home).join("extra");
        std::fs::create_dir(&extra).unwrap();
        let mut edit = loop {
            if let Update::Workspace(frame) = read.recv_blocking().unwrap() {
                registry.apply(frame);
                if let Some(edit) = registry.edit(s(&folder["workspace"]["workspaceId"])) {
                    break edit;
                }
            }
        };
        edit.paths.push(extra.to_str().unwrap().to_owned());
        let environment = other
            .rpc(
                "workspace/updateEnvironment",
                edit.request(&registry).unwrap(),
            )
            .unwrap();
        let mut check = Cancel::default();
        let snapshot = api
            .passive(&url, &check)
            .unwrap()
            .workspace_snapshot(&mut check)
            .unwrap();
        assert!(
            snapshot["environments"]
                .as_array()
                .unwrap()
                .contains(&environment["environment"])
        );
        check.stop();
        loop {
            if let Update::Workspace(frame) = read.recv_blocking().unwrap() {
                registry.apply(frame);
                if registry.environment(&folder["workspace"]) == Some(&environment["environment"]) {
                    let dirs = registry.directories(&folder["workspace"]);
                    assert_eq!(dirs.len(), 2);
                    assert_eq!(dirs[0], folder["workspace"]["path"]);
                    assert!(dirs[1].ends_with("extra"));
                    break;
                }
            }
        }
        for (method, args, key) in [
            ("agentPresets/list", json!({}), "presets"),
            ("permissionPresets/catalog", json!({}), "options"),
            ("schedule/list", json!({"request":{}}), "items"),
        ] {
            let value = api.rpc(method, args).unwrap();
            assert!(value[key].is_array());
        }
        let (notified, notices) = mpsc::channel();
        thread::spawn(move || {
            while let Ok(update) = read.recv_blocking() {
                if let Update::Interaction(v) = update
                    && v["type"] == "emit"
                {
                    for method in crate::delivery::refresh_for(s(&v["event"])) {
                        let _ = notified.send(*method);
                    }
                }
            }
        });
        let switch = cancel.clone();
        thread::spawn(move || a.listen(1, &sid, PAGE, &mut cancel, &tx, &Opened::default()));
        let mut streamed = false;
        let mut committed = false;
        while let Ok(msg) = rx.recv_blocking() {
            match msg {
                Update::Snapshot(_, _, _) => {
                    let request = json!({
                        "requestId":Uuid::new_v4().to_string(),"sessionId":id,
                        "mode":"queue","content":[{"type":"text","text":"ping"}]
                    });
                    api.rpc("session/prompt", json!({"request":request}))
                        .unwrap();
                }
                Update::Delta(_, frame) => {
                    streamed |= frame["chunk"]["type"] == "text-delta";
                }
                Update::Event(_, _, kind, batch, _) => {
                    if kind == "assistant/message" {
                        committed = batch.rows.iter().any(|r| r.body == "pong 中文");
                        break;
                    }
                    if kind == "turn/end" {
                        break;
                    }
                }
                _ => (),
            }
        }
        assert!(streamed && committed);
        let page = Page::read(
            &other
                .rpc(
                    "session/events",
                    json!({"request":{"address":address(s(&id)),"maxMessages":1}}),
                )
                .unwrap(),
        );
        assert_eq!(page.rows.back().unwrap().body, "pong 中文");
        let older_request = json!({
            "address":address(s(&id)),"maxMessages":PAGE,"beforeSeq":page.before.unwrap()
        });
        let older = Page::read(
            &api.rpc("session/events", json!({"request":older_request}))
                .unwrap(),
        );
        assert_eq!(older.rows.len(), 1);
        assert_eq!(older.rows[0].body, "ping");
        assert!(
            older.trace.records.len() > 1,
            "context missing in the trace"
        );
        switch.stop();
        drop(rx);
        assert!(
            api.rpc("session/state", json!({"request":{"sessionId":id}}))
                .is_ok()
        );
        let turns = env::var("DSH_TEST_TURNS")
            .ok()
            .and_then(|x| x.parse::<usize>().ok())
            .unwrap_or(1)
            .clamp(1, 200);
        let large = env::var_os("DSH_TEST_LARGE").is_some();
        let repeats = if large { 100_000 } else { 100 };
        for i in 1..turns {
            api.rpc(
                "session/prompt",
                json!({"request":{
                    "sessionId":id,"mode":"queue","requestId":Uuid::new_v4().to_string(),
                    "content":[{"type":"text","text":format!("{i} {}", "abcdefghij ".repeat(repeats))}]
                }}),
            )
            .unwrap();
            let wait = api
                .rpc(
                    "session/wait",
                    json!({"request":{"sessionId":id,"maxMessages":1,"timeoutMs":10000}}),
                )
                .unwrap();
            assert_eq!(wait["reason"], "idle");
        }
        let settings = |a: &Api| {
            a.rpc("settings/describe", json!({})).unwrap()["namespaces"]
                .as_array()
                .unwrap()
                .iter()
                .find(|x| x["ns"] == "session-log-deepseek")
                .unwrap()
                .clone()
        };
        let initial = settings(&other);
        let change = crate::Change {
            key: "session-log-deepseek".into(),
            enable: !initial["value"]["enabled"].as_bool().unwrap(),
            revision: initial["revision"].as_u64(),
        };
        let (method, args) = change.rpc();
        other.rpc(method, args.clone()).unwrap();
        assert_eq!(settings(&api)["value"]["enabled"], change.enable);
        assert!(api.rpc(method, args).is_err(), "stale revision accepted");
        let plugins = |a: &Api| a.rpc("pluginManager/listPlugins", json!({})).unwrap();
        let entries = plugins(&other);
        let plug = entries
            .as_array()
            .unwrap()
            .iter()
            .find(|v| {
                v["patchId"].is_string()
                    && v["enabled"] == true
                    && s(&v["moduleName"]).contains("client-ui")
            })
            .unwrap();
        let key = s(&plug["entryId"]).to_owned();
        let change = crate::Change {
            key: key.clone(),
            enable: false,
            revision: None,
        };
        let (method, args) = change.rpc();
        let status = other.rpc(method, args).unwrap();
        eprintln!("plugin outcome {}", status["application"]);
        assert!(
            plugins(&api)
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["entryId"] == key && v["enabled"] == false)
        );
        let mut observed = std::collections::HashSet::new();
        while !(observed.contains("pluginManager/listPlugins")
            && observed.contains("settings/describe"))
        {
            observed.insert(
                notices
                    .recv_timeout(Duration::from_secs(3))
                    .expect("missing shared-state notification"),
            );
        }
        let _ = other
            .rpc(
                "session/rename",
                json!({"request":{"sessionId":id,"title":"Shared test"}}),
            )
            .unwrap();
        let list = api.rpc("session/list", json!({"_request":{}})).unwrap();
        assert_eq!(
            list["items"][0]["projections"]["values"]["title"],
            "Shared test"
        );
        if large {
            let page = api
                .rpc(
                    "session/events",
                    json!({"request":{"address":address(s(&id)),"maxMessages":PAGE}}),
                )
                .unwrap();
            let bytes = serde_json::to_vec(&page).unwrap().len();
            assert!(bytes > byte_limit(PAGE));
            eprintln!("full history window: {bytes} bytes");
        }
        let loads = loaded();
        host.stop();
        // Use the desktop worker itself after a full restart. Its interactive
        // peer must still be usable after discarding a passive subscription.
        let (tx, rx) = async_channel::bounded(128);
        let jobs = start(host.clone(), tx);
        let recv = || match rx.recv_blocking().unwrap() {
            Update::Failed(e) | Update::Disconnected(_, e) => panic!("{e}"),
            Update::Older(_, _, Err(e)) | Update::Response(_, _, Err(e)) => panic!("{e}"),
            msg => msg,
        };
        let mut connected = false;
        let mut ready = false;
        while !(ready && connected) {
            match recv() {
                Update::Ready(_) => connected = true,
                Update::Interaction(v) if v["type"] == "ready" => ready = true,
                _ => (),
            }
        }
        assert!(loaded() > loads, "profile plugin did not restart");
        jobs.send(Job::Call("pluginManager/listPlugins", 0, json!({})))
            .unwrap();
        loop {
            if let Update::Response("pluginManager/listPlugins", _, Ok(data)) = recv() {
                let entries = data.as_array().unwrap();
                assert!(
                    entries
                        .iter()
                        .any(|v| v["entryId"] == key && v["enabled"] == false)
                );
                assert!(
                    entries
                        .iter()
                        .any(|v| v["moduleName"] == "dsh-desktop-test-probe"
                            && v["phase"] == "active")
                );
                break;
            }
        }
        let started = std::time::Instant::now();
        let sid = s(&id).to_owned();
        jobs.send(Job::Follow(1, sid.clone())).unwrap();
        let mut timeline = loop {
            if let Update::Snapshot(1, timeline, model) = recv() {
                assert_eq!(model["model"]["model"], "echo");
                break timeline;
            }
        };
        eprintln!(
            "cold session/follow: {} turns, {} visible rows, {} ms",
            turns,
            timeline.rows.len(),
            started.elapsed().as_millis()
        );
        assert_eq!(timeline.rows.back().unwrap().body, "pong 中文");
        if large {
            assert!(timeline.before.is_some());
        } else {
            // Headings of turns come on top of the messages.
            let heading = |r: &&crate::timeline::Row| r.role == crate::timeline::Role::Turn;
            let messages = timeline.rows.iter().filter(|r| !heading(r)).count();
            assert!(messages <= PAGE, "{messages}");
        }
        // Do this immediately after the first snapshot, before any prompt,
        // on a session that was persisted by a different process.
        jobs.send(Job::Call(
            "permissionPresets/set",
            1,
            json!({"request":{"sessionId":id,"preset":"read-only"}}),
        ))
        .unwrap();
        loop {
            if let Update::Response("permissionPresets/set", 1, Ok(data)) = recv() {
                assert_eq!(data["currentValue"], "read-only");
                break;
            }
        }
        while let Some(seq) = timeline.before {
            jobs.send(Job::Older(1, sid.clone(), seq)).unwrap();
            loop {
                if let Update::Older(1, before, Ok(page)) = recv() {
                    assert_eq!(before, seq);
                    assert!(page.last.unwrap() < seq);
                    timeline.prepend(page);
                    break;
                }
            }
        }
        // Long prompts span many rows and can cause compaction summaries.
        // Check the first row of every prompt/reply pair in order.
        assert_eq!(timeline.rows.front().unwrap().body, "ping");
        let mut messages = timeline
            .rows
            .iter()
            .filter(|r| !r.label.is_empty() && matches!(r.role, Role::User | Role::Assistant));
        for turn in 0..turns {
            let prompt = messages.next().unwrap();
            assert_eq!(prompt.role, Role::User);
            if turn > 0 {
                assert!(prompt.body.starts_with(&format!("{turn} ")));
            }
            let reply = messages.next().unwrap();
            assert_eq!(reply.role, Role::Assistant);
            assert_eq!(reply.body, "pong 中文");
        }
        assert!(messages.next().is_none());
        jobs.send(Job::Follow(2, sid.clone())).unwrap();
        loop {
            if let Update::Snapshot(2, _, state) = recv() {
                assert_eq!(state["permission"], "read-only");
                break;
            }
        }
        // A rejected change must block even a prompt already queued behind it.
        jobs.send(Job::Call(
            "permissionPresets/set",
            2,
            json!({"request":{"sessionId":id,"preset":"missing-test-preset"}}),
        ))
        .unwrap();
        jobs.send(Job::Prompt(
            2,
            sid.clone(),
            "must not run".into(),
            None,
            Uuid::new_v4(),
        ))
        .unwrap();
        for expected in ["permissionPresets/set", "session/prompt"] {
            loop {
                match rx.recv_blocking().unwrap() {
                    Update::Response(method, 2, result) => {
                        assert_eq!(method, expected);
                        assert!(result.is_err());
                        break;
                    }
                    Update::Disconnected(_, e) => panic!("{e}"),
                    _ => (),
                }
            }
        }
        jobs.send(Job::Call(
            "permissionPresets/set",
            2,
            json!({"request":{"sessionId":id,"preset":"read-only"}}),
        ))
        .unwrap();
        let request_id = Uuid::new_v4();
        let path = std::path::Path::new(&home).join("attachment.txt");
        std::fs::write(&path, "测试附件").unwrap();
        jobs.send(Job::Prompt(
            2,
            sid.clone(),
            "continue".into(),
            Some(Attached::read(path.clone())),
            request_id,
        ))
        .unwrap();
        let mut accepted = false;
        let mut received = false;
        let mut attached = false;
        while !(accepted && received) {
            match recv() {
                Update::Response("session/prompt", 2, Ok(_)) => accepted = true,
                Update::Event(2, _, kind, batch, _) if kind == "user/message" => {
                    attached |= batch
                        .rows
                        .iter()
                        .any(|r| r.label == "附件" && r.body == "attachment.txt");
                }
                Update::Event(2, _, kind, batch, _) if kind == "assistant/message" => {
                    assert_eq!(batch.rows[0].body, "pong 中文");
                    received = true
                }
                Update::Event(2, _, kind, _, _) if kind == "turn/end" && !received => {
                    panic!("no answer after resume")
                }
                _ => (),
            }
        }
        // Retry the same logical request as if the first response were lost.
        jobs.send(Job::Prompt(
            2,
            sid.clone(),
            "continue".into(),
            Some(Attached::read(path)),
            request_id,
        ))
        .unwrap();
        while !matches!(recv(), Update::Response("session/prompt", 2, Ok(_))) {}
        let verify = Api::connect(&host.launch().unwrap()).unwrap();
        verify
            .rpc(
                "session/wait",
                json!({"request":{"sessionId":id,"maxMessages":1,"timeoutMs":10000}}),
            )
            .unwrap();
        let history = verify
            .rpc(
                "session/events",
                json!({"request":{"address":address(&sid),"maxMessages":6}}),
            )
            .unwrap();
        let rows = Page::read(&history).rows;
        assert_eq!(rows.iter().filter(|r| r.body == "continue").count(), 1);
        assert!(!rows.iter().any(|r| r.body == "must not run"));
        // Only a user message contains this query. A cold index may need
        // several passes while the same connection continues servicing chat.
        let mut search = crate::search::Search::default();
        let request = search.start("continue", false);
        jobs.send(Job::Search(search.revision, request)).unwrap();
        loop {
            if let Update::Search(revision, result) = recv() {
                let page = result.unwrap();
                let indexing = page.indexing;
                assert!(search.apply(revision, Ok(page)));
                if !indexing || search.hits.contains_key(&sid) {
                    break;
                }
            }
        }
        assert!(
            search
                .hits
                .get(&sid)
                .is_some_and(|text| text.contains("continue"))
        );
        let clear = search.start("", false);
        jobs.send(Job::Search(search.revision, clear)).unwrap();
        jobs.send(Job::Begin(
            3,
            json!({
                "workspaceId":folder["workspace"]["workspaceId"],"agentPreset":"standard"
            }),
            Some(("local-test".into(), "echo".into())),
            "read-only".into(),
        ))
        .unwrap();
        let fresh = loop {
            if let Update::Response("session/create", 3, Ok(data)) = recv() {
                break s(&data["sessionId"]).to_owned();
            }
        };
        assert_ne!(fresh, sid);
        jobs.send(Job::Follow(3, fresh.clone())).unwrap();
        loop {
            if let Update::Snapshot(3, _, state) = recv() {
                assert_eq!(state["model"]["model"], "echo");
                assert_eq!(state["permission"], "read-only");
                assert_eq!(state["mode"], "standard");
                assert!(attached);
                break;
            }
        }
        // Stop the active turn, then wake the pending inbox without submitting
        // a second copy of its prompt or consuming a draft.
        for text in ["hold-for-cancel", "resume-after-stop"] {
            verify
                .prompt(&fresh, text.into(), None, Uuid::new_v4())
                .unwrap();
            if text == "hold-for-cancel" {
                while !matches!(recv(), Update::Event(3, _, kind, _, _) if kind == "user/message") {
                }
            }
        }
        let args = json!({"request":{"sessionId":fresh}});
        verify.rpc("session/cancel", args.clone()).unwrap();
        let wait = || {
            verify
                .rpc(
                    "session/wait",
                    json!({"request":{"sessionId":fresh,"timeoutMs":10000}}),
                )
                .unwrap()
        };
        let paused = wait();
        assert_eq!(paused["reason"], "idle");
        assert_eq!(paused["state"]["queue"].as_array().unwrap().len(), 1);
        jobs.send(Job::Call("session/resumeQueue", 3, args))
            .unwrap();
        loop {
            if let Update::Response("session/resumeQueue", 3, Ok(value)) = recv() {
                assert_eq!(value["accepted"], true);
                break;
            }
        }
        let resumed = wait();
        assert_eq!(resumed["reason"], "idle");
        assert_eq!(resumed["state"]["queue"], json!([]));
        let page = verify
            .rpc(
                "session/events",
                json!({"request":{"address":address(&fresh),"maxMessages":8}}),
            )
            .unwrap();
        let rows = Page::read(&page).rows;
        assert_eq!(
            rows.iter()
                .filter(|r| r.body == "resume-after-stop")
                .count(),
            1
        );
        assert_eq!(rows.back().unwrap().body, "pong 中文");
    });
    host.stop();
    result.unwrap();
}

// End only the workspace stream twice, keeping the event mux and approval
// peer alive. Recovery must use a new stream id and consume a fresh baseline.
#[test]
#[ignore = "needs an isolated loopback listener"]
fn live_harness_workspace_resubscribe() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = async_channel::bounded(8);
    let api = Api {
        client: Client::new(),
        origin,
        cookie: "local=test".into(),
    };
    let peer = thread::spawn(move || {
        api.listen(0, "", PAGE, &mut Cancel::default(), &tx, &Opened::default())
    });
    let (socket, _) = listener.accept().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let mut ws = tungstenite::accept(socket).unwrap();
    let read = |ws: &mut tungstenite::WebSocket<TcpStream>| -> Value {
        serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap()
    };
    assert_eq!(read(&mut ws)["endpoint"], "$events");
    let mut workspace = read(&mut ws);
    for failure in ["end", "error"] {
        ws.send(Message::text(
            json!({"type":failure,"streamId":workspace["streamId"]}).to_string(),
        ))
        .unwrap();
        let next = read(&mut ws);
        assert_eq!(next["endpoint"], "workspace/follow");
        assert_ne!(next["streamId"], workspace["streamId"]);
        workspace = next;
        ws.send(Message::text(json!({"type":"item","streamId":workspace["streamId"],"value":{"type":"baseline","value":{"items":[]}}}).to_string())).unwrap();
        assert!(matches!(rx.recv_blocking(), Ok(Update::WorkspaceOffline)));
        assert!(matches!(rx.recv_blocking(),Ok(Update::Workspace(v)) if v["type"]=="baseline"));
    }
    ws.close(None).unwrap();
    assert!(peer.join().unwrap().is_err());
}
