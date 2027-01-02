//! One worker group per login. Only session mutations share FIFO ordering.
//! A connection change drops the group and never replays its queued writes.
use super::*;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

pub fn setting(method: &str) -> bool {
    matches!(
        method,
        "permissionPresets/set" | "session/selectModel" | "agentPresets/select"
    )
}

/// Work that can take minutes, and is sent as a [`Job::Long`]. It must not
/// hold back a message, and nothing depends on its order.
pub fn slow(method: &str) -> bool {
    matches!(
        method,
        "pluginManager/inspect"
            | "pluginManager/installBundle"
            | "pluginManager/removeBundle"
            | "pluginManager/setBundleEnabled"
            | "pluginManager/readBundleDetail"
            | "commands/execute"
            | "actionCards/act"
    )
}

#[derive(Default)]
struct Barrier {
    epoch: u64,
    rejected: HashSet<&'static str>,
}
impl Barrier {
    fn record(&mut self, update: &Update) {
        if let Update::Response(method, epoch, result) = update
            && setting(method)
        {
            if self.epoch != *epoch {
                self.epoch = *epoch;
                self.rejected.clear();
            }
            if result.is_err() {
                self.rejected.insert(method);
            } else {
                self.rejected.remove(method);
            }
        }
    }
    fn blocks(&self, job: &Job) -> bool {
        matches!(job, Job::Prompt(epoch,..) | Job::Call("session/resumeQueue", epoch, _)
            if *epoch == self.epoch && !self.rejected.is_empty())
    }
}

#[derive(PartialEq, Eq, Debug)]
enum Lane {
    Control,
    Read,
    Page,
    Write,
    Slow,
    Media,
    Follow,
    Search,
    Workspace,
}
fn lane(job: &Job) -> Lane {
    match job {
        Job::Follow(..) | Job::Watch(..) | Job::Unwatch(..) => Lane::Follow,
        Job::CheckWorkspace(..) => Lane::Workspace,
        Job::Search(..) => Lane::Search,
        Job::Older(..) => Lane::Page,
        Job::Picture(..) => Lane::Media,
        Job::Long(..) | Job::Export(..) => Lane::Slow,
        Job::Call("session/cancel" | "$events/result", ..) => Lane::Control,
        Job::Call(
            "session/list"
            | "settings/describe"
            | "pluginManager/listPlugins"
            | "pluginManager/listBundles"
            | "schedule/list"
            | "agentPresets/list"
            | "permissionPresets/catalog"
            | "models/catalog"
            | "credentials/describe",
            ..,
        ) => Lane::Read,
        _ => Lane::Write,
    }
}

// A follow frame may already be queued for the next UI batch when a previous
// write completes. Let the registry consume those frames before checking the
// save's weak reference. Only the FIFO writer waits, never the UI or reader.
pub(super) fn directory_request(
    write: crate::workspace::DirectoryWrite,
    tx: &Sender<Update>,
) -> Result<Value> {
    let (ready, wait) = mpsc::channel();
    tx.send_blocking(Update::WorkspaceBarrier(ready))
        .map_err(|_| anyhow::anyhow!("工作区连接已断开"))?;
    wait.recv_timeout(Duration::from_secs(5))
        .context("工作区状态未能及时确认，请重试")?;
    write.into_request()
}

type SearchJob = (u64, Value, Cancel);

// Coalesce typing on one worker. A slow index or missing search endpoint
// must not hold up the catalog, history, or any session mutations.
fn search_worker(api: Api, url: String, tx: Sender<Update>) -> mpsc::Sender<SearchJob> {
    let (send, recv) = mpsc::channel();
    thread::spawn(move || {
        while let Ok(next) = recv.recv() {
            run_search(
                next,
                &tx,
                |delay| recv.recv_timeout(delay),
                |request, cancel| {
                    api.passive(&url, cancel)
                        .and_then(|peer| peer.search(request, cancel))
                },
            );
        }
    });
    send
}

fn run_search(
    mut next: SearchJob,
    tx: &Sender<Update>,
    mut wait: impl FnMut(Duration) -> Result<SearchJob, mpsc::RecvTimeoutError>,
    mut fetch: impl FnMut(&Value, &mut Cancel) -> Result<crate::search::Page>,
) {
    let debounce = Duration::from_millis(180);
    let mut delay = debounce;
    loop {
        match wait(delay) {
            Ok(newer) => {
                next = newer;
                delay = debounce;
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
            Err(mpsc::RecvTimeoutError::Timeout) => (),
        }
        let (revision, request, cancel) = &mut next;
        if cancel.stopped.is_cancelled() || tx.is_closed() {
            return;
        }
        let result = fetch(request, cancel);
        // Drop the cloned socket between attempts, keeping cancellation
        // valid throughout the wait for a newly indexed page.
        cancel.socket.lock().unwrap().take();
        let indexing = result.as_ref().is_ok_and(|page| page.indexing);
        if cancel.stopped.is_cancelled()
            || tx.send_blocking(Update::Search(*revision, result)).is_err()
            || !indexing
        {
            return;
        }
        request["continuation"] = json!(true);
        delay = (delay * 2).clamp(Duration::from_secs(2), Duration::from_secs(30));
    }
}

// Catalog requests have a single fixed payload per method. Keep at most
// one queued refresh per method in addition to a read already in flight.
#[derive(Clone, Default)]
struct Refreshes(Arc<Mutex<HashSet<&'static str>>>);
impl Refreshes {
    fn schedule(&self, method: &'static str) -> bool {
        self.0.lock().unwrap().insert(method)
    }
    fn started(&self, job: &Job) {
        if let Job::Call(method, ..) = job {
            self.0.lock().unwrap().remove(method);
        }
    }
}

fn subscription(
    api: &Api,
    url: &str,
    (epoch, id): (u64, String),
    tx: &Sender<Update>,
    opened: &Arc<Opened>,
) -> Cancel {
    let mut cancel = Cancel::default();
    let stop = cancel.clone();
    let api = api.clone();
    let (tx, opened) = (tx.clone(), opened.clone());
    let url = url.to_owned();
    thread::spawn(move || {
        let mut budget = PAGE;
        let result = (|| -> Result<()> {
            loop {
                if cancel.stopped.is_cancelled() {
                    return Ok(());
                }
                // The gateway revokes a peer when its mux closes. A smaller
                // snapshot must use a new passive peer, even on the same URL.
                let peer = if epoch == 0 {
                    api.clone()
                } else {
                    api.passive(&url, &cancel)?
                };
                match peer.listen(epoch, &id, budget, &mut cancel, &tx, &opened) {
                    Err(e)
                        if epoch != 0
                            && matches!(
                                e.downcast_ref::<tungstenite::Error>(),
                                Some(tungstenite::Error::Capacity(_))
                            ) =>
                    {
                        budget = smaller(budget)?;
                    }
                    other => return other,
                }
            }
        })();
        if let Err(e) = result
            && !cancel.stopped.is_cancelled()
        {
            let _ = tx.send_blocking(Update::Disconnected(epoch, e.to_string()));
        }
    });
    stop
}

fn watch(url: &str, key: String, method: &'static str, args: Value, tx: &Sender<Update>) -> Cancel {
    let mut cancel = Cancel::default();
    let stop = cancel.clone();
    let (tx, url) = (tx.clone(), url.to_owned());
    thread::spawn(move || {
        let forward = |value| {
            tx.send_blocking(Update::Watched(key.clone(), Some(value)))
                .is_ok()
        };
        // A closed mux revokes its peer, so each subscription has its own.
        let result = Api::login(&url, "none")
            .and_then(|peer| peer.watch(method, args, &mut cancel, forward));
        if !cancel.stopped() {
            if let Err(e) = result {
                eprintln!("{method}: {e:#}");
            }
            let _ = tx.send_blocking(Update::Watched(key, None));
        }
    });
    stop
}

pub fn start(host: Host, tx: Sender<Update>) -> mpsc::Sender<Job> {
    start_at(move || host.launch(), tx)
}
/// The same for a Harness with this address.
pub(super) fn start_at(
    address: impl FnOnce() -> Result<String> + Send + 'static,
    tx: Sender<Update>,
) -> mpsc::Sender<Job> {
    let (jobs, rx) = mpsc::channel();
    thread::spawn(move || {
        let result = address().and_then(|raw| Ok((Api::connect(&raw)?, raw)));
        let (api, url) = match result {
            Ok(v) => v,
            Err(e) => {
                let _ = tx.send_blocking(Update::Failed(format!("{e:#}")));
                return;
            }
        };
        if tx.send_blocking(Update::Ready(url.clone())).is_err() {
            return;
        }
        let opened = Arc::new(Opened::default());
        let events = subscription(&api, &url, (0, String::new()), &tx, &opened);
        let mut follow = Cancel::default();
        let mut search = Cancel::default();
        let mut check = Cancel::default();
        let searches = search_worker(api.clone(), url.clone(), tx.clone());
        let mut watches: HashMap<String, Cancel> = HashMap::new();
        let active = Arc::new(AtomicBool::new(true));
        let reads = Refreshes::default();
        let worker = |is_read: bool| {
            let (send, recv) = mpsc::channel();
            let api = api.clone();
            let tx = tx.clone();
            let active = active.clone();
            let reads = reads.clone();
            thread::spawn(move || {
                let mut barrier = Barrier::default();
                for job in recv {
                    if !active.load(Ordering::Acquire) || tx.is_closed() {
                        break;
                    }
                    if is_read {
                        reads.started(&job);
                    }
                    let update = if barrier.blocks(&job) {
                        Update::Response(
                            if matches!(job, Job::Prompt(..)) {
                                "session/prompt"
                            } else {
                                "session/resumeQueue"
                            },
                            barrier.epoch,
                            Err(anyhow::anyhow!("会话设置未生效，消息未发送，请重选设置")),
                        )
                    } else {
                        execute(&api, job, &tx)
                    };
                    barrier.record(&update);
                    if tx.send_blocking(update).is_err() {
                        break;
                    }
                }
            });
            send
        };
        let control = worker(false);
        let catalog = worker(true);
        let pages = worker(false);
        let writes = worker(false);
        let media = worker(false);
        for job in rx {
            if tx.is_closed() {
                break;
            }
            let dest = match lane(&job) {
                Lane::Workspace => {
                    let Job::CheckWorkspace(revision) = job else {
                        unreachable!()
                    };
                    check.stop();
                    check = Cancel::default();
                    let mut cancel = check.clone();
                    let deadline = check.clone();
                    let (api, url, tx) = (api.clone(), url.clone(), tx.clone());
                    let (done, wait) = mpsc::channel();
                    thread::spawn(move || {
                        let result = api
                            .passive(&url, &cancel)
                            .and_then(|peer| peer.workspace_snapshot(&mut cancel));
                        cancel.socket.lock().unwrap().take();
                        let _ = done.send(result);
                    });
                    // Bound the entire passive read, including login and
                    // handshake. Ping frames can keep a socket timeout alive.
                    thread::spawn(move || {
                        let result =
                            wait.recv_timeout(Duration::from_secs(15))
                                .unwrap_or_else(|_| {
                                    deadline.stop();
                                    Err(anyhow::anyhow!("读取工作区快照超时"))
                                });
                        let _ = tx.send_blocking(Update::WorkspaceSnapshot(revision, result));
                    });
                    continue;
                }
                Lane::Search => {
                    let Job::Search(revision, request) = job else {
                        unreachable!()
                    };
                    search.stop();
                    if !request.is_null() {
                        search = Cancel::default();
                        let _ = searches.send((revision, request, search.clone()));
                    }
                    continue;
                }
                Lane::Follow => {
                    match job {
                        Job::Follow(epoch, id) => {
                            follow.stop();
                            opened.lock().unwrap().clone_from(&id);
                            if !id.is_empty() {
                                follow = subscription(&api, &url, (epoch, id), &tx, &opened);
                            }
                        }
                        Job::Watch(key, method, args) => {
                            let next = watch(&url, key.clone(), method, args, &tx);
                            if let Some(previous) = watches.insert(key, next) {
                                previous.stop();
                            }
                        }
                        Job::Unwatch(key) => {
                            if let Some(previous) = watches.remove(&key) {
                                previous.stop();
                            }
                        }
                        _ => unreachable!(),
                    }
                    continue;
                }
                Lane::Control => &control,
                Lane::Read => {
                    if let Job::Call(method, ..) = &job
                        && !reads.schedule(method)
                    {
                        continue;
                    }
                    &catalog
                }
                Lane::Page => &pages,
                Lane::Write => &writes,
                Lane::Slow => {
                    let (api, tx) = (api.clone(), tx.clone());
                    thread::spawn(move || {
                        let _ = tx.send_blocking(execute(&api, job, &tx));
                    });
                    continue;
                }
                Lane::Media => &media,
            };
            if dest.send(job).is_err() {
                let _ = tx.send_blocking(Update::Disconnected(0, "通信任务中断".into()));
                break;
            }
        }
        active.store(false, Ordering::Release);
        events.stop();
        follow.stop();
        search.stop();
        check.stop();
        watches.values().for_each(Cancel::stop);
    });
    jobs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn search_job(revision: u64, query: &str) -> SearchJob {
        (revision, json!({"query":query}), Cancel::default())
    }

    fn search_page(complete: bool) -> Result<crate::search::Page> {
        let mut page = crate::search::Page::default();
        page.push(&json!({"type":"done","available":true,"complete":complete,
            "progress":{"state":"indexing"}}))?;
        Ok(page)
    }

    #[test]
    fn typing_debounces_and_replaces_a_pending_index_retry() {
        let (tx, rx) = async_channel::unbounded();
        // Each arrival beats the indicated timeout. None expires it immediately.
        let mut waits = [
            (180, Some(search_job(2, "ab"))),
            (180, Some(search_job(3, "abc"))),
            (180, None),
            (2000, None),
            (4000, Some(search_job(4, "abcd"))),
            (180, None),
        ]
        .into_iter();
        let mut requests = Vec::new();
        run_search(
            search_job(1, "a"),
            &tx,
            |delay| {
                let (expected, next) = waits.next().unwrap();
                assert_eq!(delay, Duration::from_millis(expected));
                next.ok_or(mpsc::RecvTimeoutError::Timeout)
            },
            |request, _| {
                requests.push(request.clone());
                search_page(request["query"] == "abcd")
            },
        );
        assert_eq!(waits.len(), 0);
        assert_eq!(
            requests,
            [
                json!({"query":"abc"}),
                json!({"query":"abc","continuation":true}),
                json!({"query":"abcd"}),
            ]
        );
        for expected in [(3, true), (3, true), (4, false)] {
            let Update::Search(revision, Ok(page)) = rx.try_recv().unwrap() else {
                panic!()
            };
            assert_eq!((revision, page.indexing), expected);
        }
        assert!(rx.is_empty());
    }

    #[test]
    fn cancellation_discards_in_flight_results_and_stops_pending_retries() {
        for in_flight in [true, false] {
            let (tx, rx) = async_channel::unbounded();
            let job = search_job(1, "abc");
            let stop = job.2.clone();
            let mut requests = 0;
            run_search(
                job,
                &tx,
                |delay| {
                    if delay == Duration::from_secs(2) {
                        assert!(!in_flight, "cancelled search scheduled a retry");
                        stop.stop();
                    }
                    Err(mpsc::RecvTimeoutError::Timeout)
                },
                |_, cancel| {
                    requests += 1;
                    assert_eq!(requests, 1);
                    if in_flight {
                        cancel.stop();
                    }
                    search_page(false)
                },
            );
            assert!(stop.stopped.is_cancelled());
            assert_eq!(rx.len(), usize::from(!in_flight));
        }
    }

    // Hold the HTTP response indefinitely. The same search worker must be able
    // to start a new login without waiting for the first server or HTTP timeout.
    #[test]
    #[ignore = "needs an isolated loopback listener"]
    fn live_harness_cancel_passive_login() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/?token=local", listener.local_addr().unwrap());
        let (arrived, requests) = mpsc::channel();
        let server = thread::spawn(move || {
            for _ in 0..2 {
                let (socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(socket);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert!(line.starts_with("GET /connect?") && line.contains("interactions=none"));
                // Keep this socket open without sending a response.
                arrived.send(reader).unwrap();
            }
        });
        let api = Api {
            client: Client::new(),
            origin: String::new(),
            cookie: String::new(),
        };
        let (tx, _updates) = async_channel::bounded(2);
        let jobs = search_worker(api, url, tx);
        let mut held = Vec::new();
        for (revision, query) in [(1, "a"), (2, "ab")] {
            let stop = Cancel::default();
            jobs.send((revision, json!({"query":query}), stop.clone()))
                .unwrap();
            held.push(requests.recv_timeout(Duration::from_secs(5)).unwrap());
            stop.stop();
        }
        server.join().unwrap();
    }

    #[test]
    fn directory_write_waits_for_already_received_follow_frames() {
        let mut registry = crate::workspace::Registry::default();
        registry.apply(json!({"type":"baseline","value":{
            "items":[{"workspaceId":"w","defaultEnvironmentId":"e"}],
            "environments":[{"environmentId":"e","resources":[{"kind":"dir","path":"/A"}]}]
        }}));
        let mut draft = registry.edit("w").unwrap();
        draft.paths.push("/B".into());
        let write = registry.prepare_save(&draft).unwrap();
        let (tx, rx) = async_channel::bounded(2);
        tx.send_blocking(Update::Workspace(
            json!({"type":"environmentRemoved","environmentId":"e"}),
        ))
        .unwrap();
        let writer = thread::spawn(move || directory_request(write, &tx));
        let Update::Workspace(frame) = rx.recv_blocking().unwrap() else {
            panic!()
        };
        let Update::WorkspaceBarrier(ready) = rx.recv_blocking().unwrap() else {
            panic!()
        };
        registry.apply(frame);
        ready.send(()).unwrap();
        assert!(writer.join().unwrap().is_err());
    }

    #[test]
    fn rejected_setting_blocks_prompt_until_confirmed() {
        let mut b = Barrier::default();
        let job = Job::Prompt(4, "session".into(), "text".into(), None, Uuid::new_v4());
        for name in [
            "permissionPresets/set",
            "session/selectModel",
            "agentPresets/select",
        ] {
            b.record(&Update::Response(name, 4, Err(anyhow::anyhow!("rejected"))));
            assert!(b.blocks(&job));
            assert!(b.blocks(&Job::Call("session/resumeQueue", 4, Value::Null)));
            b.record(&Update::Response("session/rename", 4, Ok(Value::Null)));
            assert!(b.blocks(&job));
            b.record(&Update::Response(name, 4, Ok(Value::Null)));
            assert!(!b.blocks(&job));
        }
    }
    #[test]
    fn refreshes_allow_one_trailing_read_and_controls_bypass_writes() {
        let q = Refreshes::default();
        let job = Job::Call("session/list", 1, Value::Null);
        assert!(q.schedule("session/list"));
        assert!(!q.schedule("session/list"));
        q.started(&job);
        assert!(q.schedule("session/list"));
        assert_eq!(lane(&job), Lane::Read);
        for name in ["session/cancel", "$events/result"] {
            assert_eq!(lane(&Job::Call(name, 1, Value::Null)), Lane::Control);
        }
        assert_eq!(lane(&Job::Older(1, String::new(), 2)), Lane::Page);
        assert_eq!(
            lane(&Job::Call("commands/list", 1, Value::Null)),
            Lane::Write
        );
        // Installing a package must not delay the next message.
        let install = "pluginManager/installBundle";
        let install = Job::Long("package".into(), install, Value::Null, None);
        assert_eq!(lane(&install), Lane::Slow);
        // Nor must a long log.
        let place = crate::place::Place::choose(std::env::temp_dir().join("log.zip"));
        let export = Job::Export("id".into(), "session".into(), place.unwrap());
        assert_eq!(lane(&export), Lane::Slow);
    }
}
