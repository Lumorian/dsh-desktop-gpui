//! Keep one desktop owner per Harness home/profile. Only activation requests cross
//! processes. The launch URL and cookies never enter the coordination directory.
use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    fmt::Write as _,
    fs::{self, File, TryLockError},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub struct Owner {
    lease: Option<File>,
    directory: PathBuf,
    #[cfg(target_os = "linux")]
    parent_thread: Option<std::sync::mpsc::Sender<()>>,
}

// An explicit URL always opens its own connection. Each connecting/online
// window holds a shared lock, but only an online window may own the inbox.
pub struct External {
    directory: PathBuf,
    presence: Option<File>,
}

impl External {
    pub fn register(&mut self) -> Result<()> {
        if self.presence.is_none() {
            let presence = open_lock(&self.directory, "external.lock")?;
            presence.lock_shared()?;
            self.presence = Some(presence);
        }
        Ok(())
    }

    pub fn offline(&mut self) {
        self.presence = None;
    }

    pub fn listen(&self) -> async_channel::Receiver<Incoming> {
        listen(self.directory.clone(), true)
    }
}

#[derive(Default)]
pub struct Request {
    pub web: bool,
    pub session: String,
}

impl Request {
    pub fn current() -> Self {
        Self {
            web: env::args().nth(1).as_deref() == Some("--web"),
            session: env::var("DSH_SESSION").unwrap_or_default(),
        }
    }

    pub fn merge(&mut self, next: Self) {
        self.web |= next.web;
        if !next.session.is_empty() {
            self.session = next.session;
        }
    }
}

pub fn home() -> Result<PathBuf> {
    let configured = env::var_os("DSH_HOME");
    resolve_home(configured.as_deref().map(Path::new))
}

fn resolve_home(configured: Option<&Path>) -> Result<PathBuf> {
    let user = || env::home_dir().context("无法定位用户目录");
    let dir = match configured.filter(|p| !p.to_string_lossy().trim().is_empty()) {
        None => user()?.join(".dsh"),
        Some(p) if p == Path::new("~") => user()?,
        Some(p) => match p
            .to_str()
            .and_then(|s| s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")))
        {
            Some(s) => user()?.join(s.trim_start_matches(std::path::is_separator)),
            None => p.to_owned(),
        },
    };
    // Node's path.resolve removes ".." before following any symlinks. The
    // home may not exist yet and canonicalizing it would follow links first.
    let mut resolved = PathBuf::new();
    for part in std::path::absolute(dir)?.components() {
        match part {
            Component::CurDir => (),
            Component::ParentDir => {
                resolved.pop();
            }
            _ => resolved.push(part),
        }
    }
    Ok(resolved)
}

fn directory(home: &Path, profile: &str) -> Result<PathBuf> {
    // Match Harness resolveProfileDir and the CLI's reserved Electron profile.
    ensure!(
        !matches!(profile, "" | "." | ".." | "node_modules")
            && !profile.contains(['/', '\\'])
            && !profile.eq_ignore_ascii_case("desktop"),
        "无效的 DSH_PROFILE"
    );
    let mut dir = home.join("desktop-gpui");
    // Keep common paths (including profile-web). Encode other names reversibly
    // in a separate namespace, even on case-insensitive filesystems.
    if profile.len() + "profile-".len() <= 255
        && !profile.ends_with('.')
        && profile
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b))
    {
        return Ok(dir.join(format!("profile-{profile}")));
    }
    // Bound each path component after expanding UTF-8 bytes to hex.
    for chunk in profile.as_bytes().chunks(120) {
        let mut name = String::from("encoded-");
        for b in chunk {
            write!(name, "{b:02x}")?;
        }
        dir.push(name);
    }
    Ok(dir)
}

fn open_lock(dir: &Path, name: &str) -> Result<File> {
    Ok(File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(name))?)
}

fn claim(dir: &Path) -> Result<Option<Owner>> {
    let lease = open_lock(dir, "owner.lock")?;
    match lease.try_lock() {
        Ok(()) => Ok(Some(Owner {
            lease: Some(lease),
            directory: dir.to_owned(),
            #[cfg(target_os = "linux")]
            parent_thread: None,
        })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

// Check presence before taking the inbox. Even if the previous owner just
// exited, an online standby must get the next request before any bundled start.
fn claim_bundled(dir: &Path) -> Result<Option<Owner>> {
    let presence = open_lock(dir, "external.lock")?;
    match presence.try_lock() {
        Ok(()) => claim(dir),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

const LIMIT: u64 = 512;

// Each sender has its own receipt. A delayed UI callback must never acknowledge
// another launch that replaced a timed-out request.
pub struct Incoming {
    path: PathBuf,
    request: Request,
}

impl Incoming {
    pub fn accept(self, apply: impl FnOnce(Request)) -> Result<()> {
        // A handshake can outlive the process that requested it.
        if sender_waiting(&self.path)? {
            apply(self.request);
            fs::rename(&self.path, self.path.with_extension("accepted"))?;
        }
        Ok(())
    }
}

// sender.lock serializes *all* launches. Only the lock on this request proves
// that its own sender is still waiting, even after a crash or Ctrl+C.
fn sender_waiting(path: &Path) -> Result<bool> {
    let file = match File::options().read(true).write(true).open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    match file.try_lock() {
        Err(TryLockError::WouldBlock) => Ok(true),
        Err(e) => Err(e.into()),
        Ok(()) => {
            // The UUID is never reused. A new launch may also be cleaning up.
            if let Err(e) = fs::remove_file(path)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                return Err(e.into());
            }
            Ok(false)
        }
    }
}

fn request_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path
            .file_stem()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("activate-"))
            .is_some_and(|id| Uuid::try_parse(id).is_ok())
            && matches!(
                path.extension().and_then(|s| s.to_str()),
                Some("tmp" | "pending" | "accepted")
            )
            && entry.file_type()?.is_file()
        {
            paths.push(path);
        }
    }
    Ok(paths)
}

// Only call while holding sender.lock, so a live sender's request is never removed.
fn clear_abandoned(dir: &Path) -> Result<()> {
    for stale in request_files(dir)? {
        if let Err(e) = fs::remove_file(stale)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(e.into());
        }
    }
    Ok(())
}

fn pending_request(dir: &Path) -> Result<Option<PathBuf>> {
    Ok(request_files(dir)?
        .into_iter()
        .find(|p| p.extension().is_some_and(|ext| ext == "pending")))
}

fn receive_request(path: PathBuf) -> Result<Incoming> {
    let mut request = String::new();
    File::open(&path)?
        .take(LIMIT + 1)
        .read_to_string(&mut request)?;
    ensure!(
        request.len() <= LIMIT as usize
            && request.starts_with(['0', '1'])
            && !request.contains(char::is_control),
        "无效的窗口请求"
    );
    Ok(Incoming {
        path,
        request: Request {
            web: request.starts_with('1'),
            session: request[1..].to_owned(),
        },
    })
}

impl Owner {
    // Linux sends the parent-death signal when the *spawning thread* exits.
    // A login worker can go away on reconnect while its Host is still healthy.
    #[cfg(target_os = "linux")]
    fn prepare(&self, command: &mut std::process::Command, supervise: bool) -> Result<()> {
        use std::{
            io,
            os::unix::{io::AsRawFd, process::CommandExt},
        };

        let lease = self.lease.as_ref().context("缺少桌面实例锁")?;
        let signal = if supervise {
            // If the supervisor exits prematurely, the desktop must be able
            // to wait for any survivors before returning its own lease.
            command.stdin(lease.try_clone()?);
            libc::SIGTERM
        } else {
            libc::SIGKILL
        };
        let fd = lease.as_raw_fd();
        let desktop = std::process::id();
        // SAFETY: Only use async-signal-safe operations between fork and exec.
        // Clear CLOEXEC on the child's copy only. The shared flock then outlives
        // a crashed desktop until the kernel closes the Host's descriptors.
        unsafe {
            command.pre_exec(move || {
                // The private session isolates the supervisor's group from
                // desktop signals and prevents unrelated processes joining.
                if (supervise && libc::setsid() == -1)
                    || libc::prctl(libc::PR_SET_PDEATHSIG, signal, 0, 0, 0) != 0
                    || (!supervise && libc::fcntl(fd, libc::F_SETFD, 0) == -1)
                {
                    return Err(io::Error::last_os_error());
                }
                // The desktop could already have died between fork and prctl.
                if libc::getppid() as u32 != desktop {
                    return Err(io::Error::from_raw_os_error(libc::ESRCH));
                }
                Ok(())
            });
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    pub fn supervise(
        &self,
        mut command: std::process::Command,
    ) -> Result<(
        crate::supervisor::Group,
        std::process::ChildStdout,
        std::process::ChildStderr,
    )> {
        self.prepare(&mut command, true)?;
        Ok(crate::supervisor::Group::spawn(command)?)
    }

    #[cfg(target_os = "linux")]
    pub fn spawn(&mut self, mut command: std::process::Command) -> Result<std::process::Child> {
        use std::sync::mpsc;
        self.prepare(&mut command, false)?;
        let (ready, child) = mpsc::sync_channel(0);
        let (parent, done) = mpsc::channel();
        thread::Builder::new().spawn(move || {
            let spawned = command.spawn();
            drop(command);
            if ready.send(spawned).is_ok() {
                let _ = done.recv();
            }
        })?;
        let child = child.recv()??;
        self.parent_thread = Some(parent);
        Ok(child)
    }

    pub fn release(&mut self) {
        #[cfg(target_os = "linux")]
        {
            self.parent_thread = None;
        }
        self.lease = None;
    }

    // A failed window can outlive its lease. A manual retry must respect
    // both a new bundled owner and any external window taking over.
    pub fn reclaim(&mut self) -> Result<()> {
        if self.lease.is_none() {
            *self = claim_bundled(&self.directory)?
                .context("此配置已有其他桌面窗口，请在该窗口中继续")?;
        }
        Ok(())
    }

    pub fn listen(&self) -> Option<async_channel::Receiver<Incoming>> {
        self.lease.as_ref()?;
        Some(listen(self.directory.clone(), false))
    }
}

fn listen(directory: PathBuf, external: bool) -> async_channel::Receiver<Incoming> {
    let (tx, rx) = async_channel::bounded(1);
    thread::spawn(move || {
        let mut offered = None;
        let mut elected = None;
        while !tx.is_closed() {
            // A bundled owner already holds its lease through Host shutdown.
            // An external listener releases its lease on disconnect or close.
            if external && elected.is_none() {
                elected = claim(&directory).unwrap_or_else(|e| {
                    eprintln!("无法接管窗口请求 · {e}");
                    None
                });
            }
            if (!external || elected.is_some())
                && let Ok(Some(path)) = pending_request(&directory)
                && offered.as_ref() != Some(&path)
                && matches!(sender_waiting(&path), Ok(true))
                && let Ok(request) = receive_request(path.clone())
            {
                if tx.send_blocking(request).is_err() {
                    break;
                }
                offered = Some(path);
            }
            thread::sleep(Duration::from_millis(200));
        }
    });
    rx
}

fn activate(dir: &Path, request: Request, external: bool) -> Result<Startup> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(dir)?;
    let send = open_lock(dir, "sender.lock")?;
    // Do not forward or queue an explicit launch behind a sender that might
    // be waiting for this very window to connect.
    if external {
        let mut window = External {
            directory: dir.to_owned(),
            presence: None,
        };
        window.register()?;
        match send.try_lock() {
            Ok(()) => clear_abandoned(dir)?,
            Err(TryLockError::WouldBlock) => (),
            Err(e) => return Err(e.into()),
        }
        return Ok(Startup::External(window));
    }
    // Hold sender.lock through acknowledgement. Only an interrupted sender
    // could have left mail behind when we acquire it.
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        match send.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(40))
            }
            Err(e) => return Err(e.into()),
        }
    }
    clear_abandoned(dir)?;
    if let Some(owner) = claim_bundled(dir)? {
        return Ok(Startup::Primary(owner));
    }
    let message = format!("{}{}", u8::from(request.web), request.session);
    ensure!(!message.contains(char::is_control), "无效的会话 ID");
    ensure!(message.len() <= LIMIT as usize, "会话 ID 太长");
    let path = dir.join(format!("activate-{}.pending", Uuid::new_v4()));
    let tmp = path.with_extension("tmp");
    // Hold a shared lock from publication through acknowledgement. The owner
    // must still be able to read the payload on Windows.
    let mut pending = File::create_new(&tmp)?;
    pending.write_all(message.as_bytes())?;
    pending.lock_shared()?;
    fs::rename(tmp, &path)?;
    loop {
        if let Some(result) = activation_result(dir, &path)? {
            return Ok(result);
        }
        if Instant::now() >= deadline {
            let _ = fs::remove_file(&path);
            bail!("已有桌面实例未响应，未重复启动 Harness");
        }
        thread::sleep(Duration::from_millis(40));
    }
}

fn activation_result(dir: &Path, path: &Path) -> Result<Option<Startup>> {
    // The receiver can acknowledge and close between two polls. Check *after*
    // taking the lease so that even a successful takeover honors its receipt.
    let owner = claim_bundled(dir)?;
    let receipt = path.with_extension("accepted");
    if receipt.try_exists()? {
        fs::remove_file(receipt)?;
        return Ok(Some(Startup::Forwarded));
    }
    if let Some(owner) = owner {
        fs::remove_file(path)?;
        return Ok(Some(Startup::Primary(owner)));
    }
    Ok(None)
}

pub enum Startup {
    Standalone,
    Forwarded,
    Primary(Owner),
    External(External),
}

pub fn startup(home: &Path) -> Result<Startup> {
    if matches!(
        env::args().nth(1).as_deref(),
        Some("--bench" | "--bench-stream" | "--demo")
    ) {
        return Ok(Startup::Standalone);
    }
    let dir = directory(
        home,
        &env::var("DSH_PROFILE").unwrap_or_else(|_| "web".into()),
    )?;
    activate(
        &dir,
        Request::current(),
        env::var_os("DSH_WEB_URL").is_some(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // Between fork and exec, a child also holds copies of unrelated tests'
    // file locks. Let lock tests run concurrently, excluding only the fork.
    static LOCK_TESTS: std::sync::RwLock<()> = std::sync::RwLock::new(());

    fn receive(inbox: &async_channel::Receiver<Incoming>) -> Incoming {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(request) = inbox.try_recv() {
                return request;
            }
            assert!(Instant::now() < deadline, "activation was not delivered");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn home_resolves_tilde_relative_and_missing_components_lexically() {
        let user = env::home_dir().unwrap();
        for path in [None, Some("  ")] {
            assert_eq!(
                resolve_home(path.map(Path::new)).unwrap(),
                user.join(".dsh")
            );
        }
        for path in ["~/missing/../team", r"~\missing/../team"] {
            assert_eq!(
                resolve_home(Some(Path::new(path))).unwrap(),
                user.join("team")
            );
        }
        assert_eq!(
            resolve_home(Some(Path::new("./absent/./../team"))).unwrap(),
            env::current_dir().unwrap().join("team")
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlink_followed_by_parent_does_not_redirect_home() {
        let root = env::temp_dir().join(Uuid::new_v4().to_string());
        let a = root.join("a");
        let b = root.join("b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(b.join("sub")).unwrap();
        std::os::unix::fs::symlink(b.join("sub"), a.join("current")).unwrap();
        let home = resolve_home(Some(&a.join("current/../dsh"))).unwrap();
        assert_eq!(home, a.join("dsh"));
        assert!(!b.join("dsh").exists());
        assert_eq!(
            resolve_home(Some(Path::new("/../../dsh"))).unwrap(),
            Path::new("/dsh")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn startup_requests_keep_session_and_browser_intent() {
        let mut first = Request {
            session: "a".into(),
            web: true,
        };
        first.merge(Request::default());
        assert_eq!(first.session, "a");
        first.merge(Request {
            session: "b".into(),
            web: false,
        });
        assert_eq!(first.session, "b");
        assert!(first.web);
    }

    #[test]
    fn harness_names_are_distinct_and_cannot_escape_the_coordination_directory() {
        let home = Path::new("home");
        for name in ["", ".", "..", "node_modules", "DesKtop", "a/b", r"a\b"] {
            assert!(directory(home, name).is_err(), "{name}");
        }
        let long = "测".repeat(85);
        let mut paths = std::collections::HashSet::new();
        for name in [
            "work team",
            "work-team",
            "work_team",
            "Work Team",
            "work team.",
            "work%20team",
            "CON",
            "中文 + @",
            &long,
        ] {
            let dir = directory(home, name).unwrap();
            assert!(dir.starts_with(home.join("desktop-gpui")));
            assert!(dir.iter().all(|c| c.len() <= 255));
            assert!(paths.insert(dir.to_string_lossy().to_ascii_lowercase()));
        }
    }

    #[test]
    fn single_owner_release_profile_isolation_and_stale_mail() {
        let _guard = LOCK_TESTS.read().unwrap();
        let home = env::temp_dir().join(Uuid::new_v4().to_string());
        let dir = directory(&home, "web").unwrap();
        let Startup::Primary(first) = activate(&dir, Request::default(), false).unwrap() else {
            panic!()
        };
        assert!(claim(&dir).unwrap().is_none());
        assert!(matches!(
            activate(&dir, Request::default(), true).unwrap(),
            Startup::External(_)
        ));
        let other = directory(&home, "work team").unwrap();
        assert!(matches!(
            activate(&other, Request::default(), false).unwrap(),
            Startup::Primary(_)
        ));
        drop(first);
        for suffix in ["pending", "tmp", "accepted"] {
            fs::write(
                dir.join(format!("activate-{}.{suffix}", Uuid::new_v4())),
                "1stale",
            )
            .unwrap();
        }
        assert!(matches!(
            activate(&dir, Request::default(), false).unwrap(),
            Startup::Primary(_)
        ));
        assert!(request_files(&dir).unwrap().is_empty());
        fs::remove_dir_all(home).unwrap();
    }

    fn external(dir: &Path) -> External {
        let Startup::External(window) = activate(dir, Request::default(), true).unwrap() else {
            panic!("explicit URL was rerouted")
        };
        window
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn host_holds_lease_until_parent_death_stops_it() {
        use std::{os::unix::process::ExitStatusExt, process::Command};

        let _guard = LOCK_TESTS.write().unwrap();
        let dir = env::temp_dir().join(Uuid::new_v4().to_string());
        let Startup::Primary(mut owner) = activate(&dir, Request::default(), false).unwrap() else {
            panic!()
        };
        let mut command = Command::new("/bin/sleep");
        command.arg("5");
        let mut host = owner.spawn(command).unwrap();
        // Simulate the desktop losing its descriptor before the kernel
        // delivers the parent-death signal. No other owner may take over yet.
        owner.lease = None;
        assert!(host.try_wait().unwrap().is_none());
        assert!(claim_bundled(&dir).unwrap().is_none());
        drop(owner);
        assert_eq!(host.wait().unwrap().signal(), Some(libc::SIGKILL));
        assert!(claim_bundled(&dir).unwrap().is_some());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn manual_retry_respects_the_new_owner_and_external_presence() {
        let _guard = LOCK_TESTS.read().unwrap();
        let dir = env::temp_dir().join(Uuid::new_v4().to_string());
        let Startup::Primary(mut failed) = activate(&dir, Request::default(), false).unwrap()
        else {
            panic!()
        };
        failed.reclaim().unwrap();
        assert!(claim(&dir).unwrap().is_none());
        failed.release();
        assert!(failed.listen().is_none());
        let replacement = claim_bundled(&dir).unwrap().unwrap();
        assert!(failed.reclaim().is_err());
        let attached = external(&dir);
        drop(replacement);
        assert!(failed.reclaim().is_err());
        drop(attached);
        failed.reclaim().unwrap();
        assert!(claim(&dir).unwrap().is_none());
        drop(failed);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_start_yields_an_unconfirmed_launch_to_the_sender() {
        let _guard = LOCK_TESTS.read().unwrap();
        let dir = env::temp_dir().join(Uuid::new_v4().to_string());
        let Startup::Primary(owner) = activate(&dir, Request::default(), false).unwrap() else {
            panic!()
        };
        let host = crate::harness::Host::new(dir.clone(), Some(owner));
        thread::scope(|scope| {
            let sender = scope.spawn(|| activate(&dir, Request::default(), false).unwrap());
            let deadline = Instant::now() + Duration::from_secs(5);
            while pending_request(&dir).unwrap().is_none() {
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(10));
            }
            assert!(host.release_if_stopped());
            let Startup::Primary(_replacement) = sender.join().unwrap() else {
                panic!("failed window acknowledged the launch")
            };
            assert!(request_files(&dir).unwrap().is_empty());
            assert!(claim(&dir).unwrap().is_none());
        });
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_external_login_leaves_no_owner_and_can_reconnect() {
        let _guard = LOCK_TESTS.read().unwrap();
        let dir = env::temp_dir().join(Uuid::new_v4().to_string());
        let mut window = external(&dir);
        assert!(
            claim(&dir).unwrap().is_some(),
            "connecting window claimed inbox"
        );
        assert!(claim_bundled(&dir).unwrap().is_none());
        window.offline();
        assert!(claim_bundled(&dir).unwrap().is_some());
        window.register().unwrap();
        assert!(claim_bundled(&dir).unwrap().is_none());
        drop(window);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn external_standby_accepts_an_unacknowledged_launch_after_disconnect() {
        let _guard = LOCK_TESTS.read().unwrap();
        let dir = env::temp_dir().join(Uuid::new_v4().to_string());
        let mut first = external(&dir);
        let original = first.listen();
        thread::scope(|scope| {
            let sender = scope.spawn(|| {
                activate(
                    &dir,
                    Request {
                        session: "target".into(),
                        web: true,
                    },
                    false,
                )
                .unwrap()
            });
            let unaccepted = receive(&original);
            let second = external(&dir);
            let standby = second.listen();
            assert!(unaccepted.path.exists());
            drop(original);
            first.offline();
            assert!(claim_bundled(&dir).unwrap().is_none());
            let incoming = receive(&standby);
            assert_eq!(incoming.path, unaccepted.path);
            incoming
                .accept(|r| {
                    assert_eq!(r.session, "target");
                    assert!(r.web);
                })
                .unwrap();
            assert!(matches!(sender.join().unwrap(), Startup::Forwarded));
            assert!(request_files(&dir).unwrap().is_empty());
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while claim_bundled(&dir).unwrap().is_none() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn interrupted_sender_cannot_navigate_or_open_the_browser_after_reconnect() {
        let _guard = LOCK_TESTS.read().unwrap();
        let dir = env::temp_dir().join(Uuid::new_v4().to_string());
        fs::create_dir(&dir).unwrap();
        let path = dir.join(format!("activate-{}.pending", Uuid::new_v4()));
        let mut sender = File::create_new(&path).unwrap();
        sender.write_all(b"1target").unwrap();
        sender.lock_shared().unwrap();
        assert!(sender_waiting(&path).unwrap());
        let incoming = receive_request(path.clone()).unwrap();
        // SIGINT closes handles without unlinking the pending file. Another
        // launcher owning sender.lock must not make this UUID valid again.
        drop(sender);
        let next = open_lock(&dir, "sender.lock").unwrap();
        next.try_lock().unwrap();
        incoming.accept(|_| panic!("cancelled launch")).unwrap();
        assert!(!path.exists());
        assert!(!path.with_extension("accepted").exists());
        drop(next);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn accepted_web_request_stays_forwarded_after_the_receiver_exits() {
        let _guard = LOCK_TESTS.read().unwrap();
        let dir = env::temp_dir().join(Uuid::new_v4().to_string());
        let window = external(&dir);
        let owner = claim(&dir).unwrap().unwrap();
        let path = dir.join(format!("activate-{}.pending", Uuid::new_v4()));
        let mut sender = File::create_new(&path).unwrap();
        sender.write_all(b"1").unwrap();
        sender.lock_shared().unwrap();
        receive_request(path.clone())
            .unwrap()
            .accept(|request| assert!(request.web))
            .unwrap();
        drop(owner);
        drop(window);
        assert!(matches!(
            activation_result(&dir, &path).unwrap(),
            Some(Startup::Forwarded)
        ));
        drop(sender);
        assert!(request_files(&dir).unwrap().is_empty());
        assert!(claim_bundled(&dir).unwrap().is_some());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_a_window_accepting_the_request_acknowledges_it() {
        let _guard = LOCK_TESTS.read().unwrap();
        let home = env::temp_dir().join(Uuid::new_v4().to_string());
        let dir = directory(&home, "work team").unwrap();
        let Startup::Primary(first) = activate(&dir, Request::default(), false).unwrap() else {
            panic!()
        };
        let inbox = first.listen().unwrap();
        thread::scope(|scope| {
            let sender = scope.spawn(|| {
                activate(
                    &dir,
                    Request {
                        web: true,
                        session: "test".into(),
                    },
                    false,
                )
                .unwrap()
            });
            let incoming = receive(&inbox);
            let mut accepted = Request::default();
            incoming
                .accept(|request| {
                    assert!(pending_request(&dir).unwrap().is_some());
                    accepted.merge(request);
                })
                .unwrap();
            assert_eq!(accepted.session, "test");
            assert!(accepted.web);
            assert!(matches!(sender.join().unwrap(), Startup::Forwarded));
            assert!(request_files(&dir).unwrap().is_empty());

            // The listener has read the next request, but its window closes
            // before accepting it. The waiting sender must take ownership.
            let next = scope.spawn(|| activate(&dir, Request::default(), false).unwrap());
            let unaccepted = receive(&inbox);
            assert!(pending_request(&dir).unwrap().is_some());
            drop(inbox);
            drop(first);
            let Startup::Primary(owner) = next.join().unwrap() else {
                panic!()
            };
            assert!(claim(&dir).unwrap().is_none());
            assert!(request_files(&dir).unwrap().is_empty());
            unaccepted.accept(|_| panic!("expired request")).unwrap();
            drop(owner);
        });
        fs::remove_dir_all(home).unwrap();
    }
}
