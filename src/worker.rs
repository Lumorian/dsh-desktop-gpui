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
        matches!(job,Job::Prompt(epoch,..) if *epoch==self.epoch && !self.rejected.is_empty())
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
}
fn lane(job: &Job) -> Lane {
    match job {
        Job::Follow(..) | Job::Watch(..) | Job::Unwatch(..) => Lane::Follow,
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
            && !cancel.0.lock().unwrap().0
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
                            "session/prompt",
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
        let media = worker(false);
        for job in rx {
            if tx.is_closed() {
                break;
            }
            let dest = match lane(&job) {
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
                        let _ = tx.send_blocking(execute(&api, job));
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
        watches.values().for_each(Cancel::stop);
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
