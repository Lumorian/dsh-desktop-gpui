//! One worker group per login. Only session mutations share FIFO ordering.
//! A connection change drops the group and never replays its queued writes.
use super::*;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

pub fn setting(method: &str) -> bool {
    matches!(
        method,
        "permissionPresets/set" | "session/selectModel" | "agentPresets/select"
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
    Follow,
    Search,
}
fn lane(job: &Job) -> Lane {
    match job {
        Job::Follow(..) => Lane::Follow,
        Job::Search(..) => Lane::Search,
        Job::Older(..) => Lane::Page,
        Job::Call("session/cancel" | "$events/result", ..) => Lane::Control,
        Job::Call(
            "session/list"
            | "settings/describe"
            | "pluginManager/listPlugins"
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

// Coalesce typing on one worker. A slow index or missing search endpoint
// must not hold up the catalog, history, or any session mutations.
fn search_worker(url: String, tx: Sender<Update>) -> mpsc::Sender<(u64, Value, Cancel)> {
    let (send, recv) = mpsc::channel::<(u64, Value, Cancel)>();
    thread::spawn(move || {
        let debounce = Duration::from_millis(180);
        while let Ok(mut next) = recv.recv() {
            let mut delay = debounce;
            loop {
                match recv.recv_timeout(delay) {
                    Ok(newer) => {
                        next = newer;
                        delay = debounce;
                        continue;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    Err(mpsc::RecvTimeoutError::Timeout) => (),
                }
                let (revision, request, cancel) = &mut next;
                if cancel.0.lock().unwrap().0 || tx.is_closed() {
                    break;
                }
                let result = Api::login(&url, "none").and_then(|peer| peer.search(request, cancel));
                // Drop the cloned socket between attempts, keeping cancellation
                // valid throughout the wait for a newly indexed page.
                cancel.0.lock().unwrap().1.take();
                let indexing = result.as_ref().is_ok_and(|page| page.indexing);
                if cancel.0.lock().unwrap().0
                    || tx.send_blocking(Update::Search(*revision, result)).is_err()
                    || !indexing
                {
                    break;
                }
                request["continuation"] = json!(true);
                delay = (delay * 2).clamp(Duration::from_secs(2), Duration::from_secs(30));
            }
        }
    });
    send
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

fn subscription(api: &Api, url: &str, epoch: u64, id: String, tx: &Sender<Update>) -> Cancel {
    let mut cancel = Cancel::default();
    let stop = cancel.clone();
    let api = api.clone();
    let tx = tx.clone();
    let url = url.to_owned();
    thread::spawn(move || {
        let mut budget = PAGE;
        let result = (|| -> Result<()> {
            loop {
                if cancel.0.lock().unwrap().0 {
                    return Ok(());
                }
                // The gateway revokes a peer when its mux closes. A smaller
                // snapshot must use a new passive peer, even on the same URL.
                let peer = if epoch == 0 {
                    api.clone()
                } else {
                    Api::login(&url, "none")?
                };
                match peer.listen(epoch, &id, budget, &mut cancel, &tx) {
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
            && !cancel.0.lock().unwrap().0
        {
            let _ = tx.send_blocking(Update::Disconnected(epoch, e.to_string()));
        }
    });
    stop
}

pub fn start(host: Host, tx: Sender<Update>) -> mpsc::Sender<Job> {
    let (jobs, rx) = mpsc::channel();
    thread::spawn(move || {
        let result = host.launch().and_then(|raw| Ok((Api::connect(&raw)?, raw)));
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
        let events = subscription(&api, &url, 0, String::new(), &tx);
        let mut follow = Cancel::default();
        let mut search = Cancel::default();
        let searches = search_worker(url.clone(), tx.clone());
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
                        execute(&api, job)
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
        for job in rx {
            if tx.is_closed() {
                break;
            }
            let dest = match lane(&job) {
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
                    let Job::Follow(epoch, id) = job else {
                        unreachable!()
                    };
                    follow.stop();
                    if !id.is_empty() {
                        follow = subscription(&api, &url, epoch, id, &tx);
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
    });
    jobs
}

#[cfg(test)]
mod tests {
    use super::*;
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
    }
}
