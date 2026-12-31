//! Keep one desktop owner per Harness home/profile. Only activation requests cross
//! processes. The launch URL and cookies never enter the coordination directory.
use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    fmt::Write as _,
    fs::{self, File, TryLockError},
    io::{Read, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use uuid::Uuid;

pub struct Owner {
    _lease: File,
    directory: PathBuf,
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

fn home() -> Result<PathBuf> {
    let user = || env::home_dir().context("无法定位用户目录");
    let Some(dir) = env::var_os("DSH_HOME").filter(|s| !s.to_string_lossy().trim().is_empty())
    else {
        return Ok(user()?.join(".dsh"));
    };
    if dir == "~" {
        return user();
    }
    if let Some(s) = dir
        .to_str()
        .and_then(|s| s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")))
    {
        return Ok(user()?.join(s.trim_start_matches(std::path::is_separator)));
    }
    Ok(dir.into())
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
            _lease: lease,
            directory: dir.to_owned(),
        })),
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
        if self.path.try_exists()? {
            apply(self.request);
            fs::rename(&self.path, self.path.with_extension("accepted"))?;
        }
        Ok(())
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
    pub fn listen(&self) -> async_channel::Receiver<Incoming> {
        let (tx, rx) = async_channel::bounded(1);
        let directory = self.directory.clone();
        thread::spawn(move || {
            let mut offered = None;
            while !tx.is_closed() {
                thread::sleep(Duration::from_millis(200));
                if let Ok(Some(path)) = pending_request(&directory)
                    && offered.as_ref() != Some(&path)
                    && let Ok(request) = receive_request(path.clone())
                {
                    if tx.send_blocking(request).is_err() {
                        break;
                    }
                    offered = Some(path);
                }
            }
        });
        rx
    }
}

fn activate(dir: &Path, request: Request, external: bool) -> Result<Startup> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(dir)?;
    // Hold sender.lock through acknowledgement. Only an interrupted sender
    // could have left mail behind when we acquire it.
    let deadline = Instant::now() + Duration::from_secs(8);
    let send = open_lock(dir, "sender.lock")?;
    loop {
        match send.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(40))
            }
            Err(e) => return Err(e.into()),
        }
    }
    for stale in request_files(dir)? {
        if let Err(e) = fs::remove_file(stale)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(e.into());
        }
    }
    if let Some(owner) = claim(dir)? {
        return Ok(Startup::Primary(owner));
    }
    // Explicitly supplied credentials must never be rerouted to another host.
    if external {
        return Ok(Startup::Standalone);
    }
    let message = format!("{}{}", u8::from(request.web), request.session);
    ensure!(!message.contains(char::is_control), "无效的会话 ID");
    ensure!(message.len() <= LIMIT as usize, "会话 ID 太长");
    let path = dir.join(format!("activate-{}.pending", Uuid::new_v4()));
    let tmp = path.with_extension("tmp");
    let receipt = path.with_extension("accepted");
    File::create_new(&tmp)?.write_all(message.as_bytes())?;
    fs::rename(tmp, &path)?;
    loop {
        if let Some(owner) = claim(dir)? {
            let _ = fs::remove_file(&path);
            let _ = fs::remove_file(&receipt);
            return Ok(Startup::Primary(owner));
        }
        if receipt.try_exists()? {
            fs::remove_file(receipt)?;
            return Ok(Startup::Forwarded);
        }
        if Instant::now() >= deadline {
            let _ = fs::remove_file(&path);
            bail!("已有桌面实例未响应，未重复启动 Harness");
        }
        thread::sleep(Duration::from_millis(40));
    }
}

pub enum Startup {
    Standalone,
    Forwarded,
    Primary(Owner),
}

pub fn startup() -> Result<Startup> {
    if matches!(
        env::args().nth(1).as_deref(),
        Some("--bench" | "--bench-stream" | "--demo")
    ) {
        return Ok(Startup::Standalone);
    }
    let dir = directory(
        &home()?,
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
        let home = env::temp_dir().join(Uuid::new_v4().to_string());
        let dir = directory(&home, "web").unwrap();
        let Startup::Primary(first) = activate(&dir, Request::default(), false).unwrap() else {
            panic!()
        };
        assert!(claim(&dir).unwrap().is_none());
        assert!(matches!(
            activate(&dir, Request::default(), true).unwrap(),
            Startup::Standalone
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

    #[test]
    fn only_a_window_accepting_the_request_acknowledges_it() {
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
        let home = env::temp_dir().join(Uuid::new_v4().to_string());
        let dir = directory(&home, "work team").unwrap();
        let Startup::Primary(first) = activate(&dir, Request::default(), false).unwrap() else {
            panic!()
        };
        let inbox = first.listen();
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
