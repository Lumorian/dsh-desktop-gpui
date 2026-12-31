//! Keep one desktop owner per Harness home/profile. Only activation requests cross
//! processes. The launch URL and cookies never enter the coordination directory.
use anyhow::{Context, Result, bail, ensure};
use std::{
    env,
    fs::{self, File, TryLockError},
    io::{Read, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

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
    // Prefix even simple names to avoid Windows device names and dot components.
    ensure!(
        !profile.is_empty()
            && profile
                .chars()
                .all(|c| c.is_alphanumeric() || "-_.".contains(c)),
        "无效的 DSH_PROFILE"
    );
    Ok(home.join("desktop-gpui").join(format!("profile-{profile}")))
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

fn receive_request(directory: &Path) -> Result<Option<Request>> {
    let path = directory.join("activate");
    match path.symlink_metadata() {
        Ok(meta) => ensure!(meta.is_file(), "无效的窗口请求文件"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let mut request = String::new();
    File::open(&path)?
        .take(LIMIT + 1)
        .read_to_string(&mut request)?;
    fs::remove_file(path)?;
    ensure!(
        request.len() <= LIMIT as usize
            && request.starts_with(['0', '1'])
            && !request.contains(char::is_control),
        "无效的窗口请求"
    );
    Ok(Some(Request {
        web: request.starts_with('1'),
        session: request.get(1..).unwrap_or_default().to_owned(),
    }))
}

impl Owner {
    pub fn listen(&self) -> async_channel::Receiver<Request> {
        let (tx, rx) = async_channel::bounded(4);
        let directory = self.directory.clone();
        thread::spawn(move || {
            while !tx.is_closed() {
                thread::sleep(Duration::from_millis(200));
                if let Ok(Some(request)) = receive_request(&directory)
                    && tx.send_blocking(request).is_err()
                {
                    break;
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
    // Hold sender.lock through acknowledgement. New owners can safely discard
    // any mailbox left over from an interrupted activation before listening.
    let deadline = Instant::now() + Duration::from_secs(8);
    let path = dir.join("activate");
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
    if let Some(owner) = claim(dir)? {
        if let Err(e) = fs::remove_file(&path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(e.into());
        }
        return Ok(Startup::Primary(owner));
    }
    // Explicitly supplied credentials must never be rerouted to another host.
    if external {
        return Ok(Startup::Standalone);
    }
    let message = format!("{}{}", u8::from(request.web), request.session);
    ensure!(!message.contains(char::is_control), "无效的会话 ID");
    ensure!(message.len() <= LIMIT as usize, "会话 ID 太长");
    let tmp = dir.join(uuid::Uuid::new_v4().to_string());
    File::create_new(&tmp)?.write_all(message.as_bytes())?;
    fs::rename(tmp, &path)?;
    while path.try_exists()? {
        if let Some(owner) = claim(dir)? {
            let _ = fs::remove_file(&path);
            return Ok(Startup::Primary(owner));
        }
        if Instant::now() >= deadline {
            let _ = fs::remove_file(&path);
            bail!("已有桌面实例未响应，未重复启动 Harness");
        }
        thread::sleep(Duration::from_millis(40));
    }
    Ok(Startup::Forwarded)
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
    fn single_owner_release_profile_isolation_and_stale_mail() {
        let home = env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let dir = directory(&home, "web").unwrap();
        assert!(directory(&home, "../web").is_err());
        let Startup::Primary(first) = activate(&dir, Request::default(), false).unwrap() else {
            panic!()
        };
        assert!(claim(&dir).unwrap().is_none());
        assert!(matches!(
            activate(&dir, Request::default(), true).unwrap(),
            Startup::Standalone
        ));
        let other = directory(&home, "test").unwrap();
        assert!(matches!(
            activate(&other, Request::default(), false).unwrap(),
            Startup::Primary(_)
        ));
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
            let deadline = Instant::now() + Duration::from_secs(5);
            let received = loop {
                if let Some(r) = receive_request(&dir).unwrap() {
                    break r;
                }
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(10));
            };
            assert_eq!(received.session, "test");
            assert!(received.web);
            assert!(matches!(sender.join().unwrap(), Startup::Forwarded));
        });
        drop(first);
        fs::write(dir.join("activate"), "1stale").unwrap();
        assert!(matches!(
            activate(&dir, Request::default(), false).unwrap(),
            Startup::Primary(_)
        ));
        assert!(receive_request(&dir).unwrap().is_none());
        fs::remove_dir_all(home).unwrap();
    }
}
