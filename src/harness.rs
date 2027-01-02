//! The local Harness is the only writer. Use its authenticated Typert gateway,
//! never open session databases or duplicate the profile in the client.
use crate::{
    calls::Picture,
    instance,
    pictures::{Attached, PIXELS, Preview},
    place::Place,
    slash,
    timeline::{Batch, PAGE, Page, Timeline, parse, s},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use async_channel::Sender;
use gpui::ImageFormat;
use reqwest::{blocking::Client, redirect::Policy};
use serde_json::{Value, json};
use std::{
    env,
    io::{BufRead, BufReader, Read},
    net::{Shutdown, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};
use tungstenite::{Message, client::IntoClientRequest};
use url::Url;
use uuid::Uuid;

// Resolve from the executable, including when launched from Finder or a shortcut.
pub(crate) fn launcher() -> Result<Command> {
    if let Some(path) = env::var_os("DSH_BIN") {
        if Path::new(&path).extension().is_some_and(|ext| ext == "js") {
            let mut cmd = Command::new("node");
            cmd.arg(path);
            return Ok(cmd);
        }
        return Ok(Command::new(path));
    }
    let exe = env::current_exe()?;
    let dir = exe.parent().context("无法定位应用目录")?;
    let runtime = env::var_os("DSH_RUNTIME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            #[cfg(target_os = "macos")]
            if dir.ends_with("Contents/MacOS") {
                return dir.parent().unwrap().join("Resources/runtime");
            }
            dir.join("runtime")
        });
    let bin = runtime.join("bin");
    let modules = runtime.join("node_modules");
    let node = bin.join(if cfg!(windows) { "node.exe" } else { "node" });
    let entry = modules.join("@deepseek-ai/dsh/lib/bin.js");
    ensure!(
        node.is_file() && entry.is_file(),
        "应用缺少内置运行环境，请完整解压桌面包。源码构建请先运行 python3 packaging/bundle.py --stage-only。"
    );
    let mut paths = vec![bin, modules.join(".bin")];
    let inherited = env::var_os("PATH");
    #[cfg(test)]
    let inherited = inherited.filter(|_| env::var_os("DSH_TEST_EMPTY_PATH").is_none());
    if let Some(path) = inherited {
        paths.extend(env::split_paths(&path).filter(|p| !p.as_os_str().is_empty()));
    }
    let mut cmd = Command::new(node);
    cmd.arg(entry)
        .env("PATH", env::join_paths(paths)?)
        .env_remove("NODE_PATH")
        .env_remove("NODE_OPTIONS");
    Ok(cmd)
}

#[derive(Clone)]
pub struct Host(Arc<Mutex<Process>>);
#[derive(Default)]
struct Process {
    home: std::path::PathBuf,
    // Keep the lease across window teardown until the child has stopped.
    owner: Option<instance::Owner>,
    child: Option<Child>,
    #[cfg(target_os = "linux")]
    group: Option<crate::supervisor::Group>,
    url: Option<String>,
    quitting: bool,
}
impl Process {
    fn spawn(
        &mut self,
        mut cmd: Command,
    ) -> Result<(std::process::ChildStdout, std::process::ChildStderr)> {
        #[cfg(target_os = "linux")]
        let mut child = match &mut self.owner {
            Some(owner) if env::var_os("DSH_BIN").is_some() => {
                let (group, stdout, stderr) = owner.supervise(cmd)?;
                self.group = Some(group);
                return Ok((stdout, stderr));
            }
            Some(owner) => owner.spawn(cmd)?,
            None => cmd.spawn()?,
        };
        #[cfg(not(target_os = "linux"))]
        let mut child = cmd.spawn()?;
        let pipes = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        self.child = Some(child);
        Ok(pipes)
    }
    fn stopped(&mut self) -> std::io::Result<bool> {
        #[cfg(target_os = "linux")]
        if let Some(group) = &self.group {
            if !group.stopped() {
                return Ok(false);
            }
            self.group = None;
            self.url = None;
        }
        if let Some(child) = &mut self.child {
            if child.try_wait()?.is_none() {
                return Ok(false);
            }
            self.child = None;
            self.url = None;
        }
        Ok(true)
    }
}
impl Default for Host {
    fn default() -> Self {
        Self::new(std::env::temp_dir().join("dsh-desktop-test-home"), None)
    }
}

impl Host {
    pub fn new(home: std::path::PathBuf, owner: Option<instance::Owner>) -> Self {
        Self(Arc::new(Mutex::new(Process {
            home,
            owner,
            ..Default::default()
        })))
    }

    pub fn listen(&self) -> Option<async_channel::Receiver<instance::Incoming>> {
        self.0
            .lock()
            .unwrap()
            .owner
            .as_ref()
            .and_then(instance::Owner::listen)
    }
    pub fn stopped(&self) -> bool {
        self.0.lock().unwrap().stopped().unwrap_or(false)
    }
    pub fn draining(&self) -> bool {
        #[cfg(target_os = "linux")]
        if let Some(group) = &self.0.lock().unwrap().group {
            return group.draining();
        }
        false
    }
    pub fn release_if_stopped(&self) -> bool {
        let mut process = self.0.lock().unwrap();
        if !process.stopped().unwrap_or(false) {
            return false;
        }
        if let Some(owner) = &mut process.owner {
            owner.release();
        }
        true
    }
    pub fn shutdown(&self) {
        self.0.lock().unwrap().quitting = true;
        self.stop();
    }
    pub fn stop(&self) {
        let mut process = self.0.lock().unwrap();
        process.url = None;
        #[cfg(target_os = "linux")]
        if let Some(group) = process.group.take() {
            group.stop();
        }
        if let Some(mut child) = process.child.take() {
            // dsh treats SIGTERM as a supervised stop and flushes its log.
            #[cfg(unix)]
            if child.try_wait().ok() == Some(None) {
                let _ = Command::new("/bin/kill")
                    .args(["-TERM", &child.id().to_string()])
                    .status();
                for _ in 0..60 {
                    if matches!(child.try_wait(), Ok(Some(_))) {
                        return;
                    }
                    thread::sleep(Duration::from_millis(50));
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
    fn launch(&self) -> Result<String> {
        if let Some(url) = env::var_os("DSH_WEB_URL") {
            return url.into_string().ok().context("无效的 DSH_WEB_URL");
        }
        let mut guard = self.0.lock().unwrap();
        ensure!(!guard.quitting, "应用正在退出");
        #[cfg(target_os = "linux")]
        let supervise = guard.owner.is_some() && env::var_os("DSH_BIN").is_some();
        #[cfg(target_os = "linux")]
        let mut cmd = if supervise {
            let mut cmd = Command::new("/proc/self/exe");
            cmd.arg(crate::supervisor::FLAG);
            cmd
        } else {
            launcher()?
        };
        #[cfg(not(target_os = "linux"))]
        let mut cmd = launcher()?;
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        }
        cmd.args([
            "--profile",
            &env::var("DSH_PROFILE").unwrap_or_else(|_| "web".into()),
            "--host",
            "127.0.0.1",
            "--port",
            "0",
            "--no-open",
        ])
        .env_remove("DSH_WEB_URL")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        if let Some(owner) = &mut guard.owner {
            owner.reclaim()?;
        }
        if !guard.stopped()? {
            return guard.url.clone().context("服务仍在启动");
        }
        cmd.env("DSH_HOME", &guard.home);
        let (stdout, stderr) = guard
            .spawn(cmd)
            .context("启动 Harness 失败，请检查应用文件和执行权限")?;
        let (tx, rx) = mpsc::channel();
        fn drain(pipe: impl std::io::Read + Send + 'static, tx: mpsc::Sender<String>) {
            thread::spawn(move || {
                for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                    if let Some(url) = line
                        .split_whitespace()
                        .find(|w| w.starts_with("http://127.0.0.1:") && w.contains("?token="))
                    {
                        let _ = tx.send(url.into());
                    }
                }
            });
        }
        drain(stdout, tx.clone());
        drain(stderr, tx);
        drop(guard);
        match rx.recv_timeout(Duration::from_secs(60)) {
            Ok(url) => {
                self.0.lock().unwrap().url = Some(url.clone());
                Ok(url)
            }
            Err(_) => {
                self.stop();
                bail!("未获取 dsh web 启动地址，请检查 profile 和 Harness 启动日志")
            }
        }
    }
}

#[derive(Clone)]
pub(crate) struct Api {
    client: Client,
    origin: String,
    cookie: String,
}

fn endpoint(raw: &str) -> Result<(String, String)> {
    let url = Url::parse(raw).map_err(|_| anyhow::anyhow!("无效的 DSH_WEB_URL"))?;
    ensure!(
        url.scheme() == "http"
            && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
            && url.path() == "/"
            && url.username().is_empty()
            && url.password().is_none(),
        "仅支持本机 HTTP 根地址"
    );
    let token = url
        .query_pairs()
        .find(|(k, _)| k == "token")
        .context("DSH_WEB_URL 缺少启动 token")?
        .1
        .into_owned();
    ensure!(!token.is_empty(), "空 token");
    Ok((url.origin().ascii_serialization(), token))
}

impl Api {
    const HTTP_TIMEOUT: Duration = Duration::from_secs(45);

    fn http() -> reqwest::ClientBuilder {
        reqwest::Client::builder()
            .no_proxy()
            .redirect(Policy::none())
    }
    /// Login as a client that can answer approvals and questions.
    pub(crate) fn login(raw: &str, interactions: &str) -> Result<Self> {
        let client = reqwest::blocking::ClientBuilder::from(Self::http())
            .timeout(Self::HTTP_TIMEOUT)
            .build()?;
        Self::login_with(raw, interactions, &Cancel::default(), client)
    }
    fn connect(raw: &str) -> Result<Self> {
        let client = reqwest::blocking::ClientBuilder::from(Self::http())
            .timeout(Self::HTTP_TIMEOUT)
            .build()?;
        Self::login_with(raw, "answer", &Cancel::default(), client)
    }
    fn passive(&self, raw: &str, cancel: &Cancel) -> Result<Self> {
        // Each peer gets its own cookie and mux, without spawning another
        // blocking RPC client thread for every keystroke or index retry.
        Self::login_with(raw, "none", cancel, self.client.clone())
    }
    fn login_with(raw: &str, interactions: &str, cancel: &Cancel, client: Client) -> Result<Self> {
        let (origin, token) = endpoint(raw)?;
        let mut url = Url::parse(&format!("{origin}/connect"))?;
        url.query_pairs_mut()
            .append_pair("token", &token)
            .append_pair("interactions", interactions);
        // The blocking client cannot interrupt /connect. Drive just this request
        // on the calling worker so cancellation drops both the future and its
        // HTTP connection before the worker starts the next passive login.
        let r = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(cancel.stopped.run_until_cancelled(async {
                Self::http()
                    .timeout(Self::HTTP_TIMEOUT)
                    .build()?
                    .get(url)
                    .header("origin", &origin)
                    .send()
                    .await
                    .map_err(|e| e.without_url())
            }))
            .context("登录已取消")??;
        ensure!(r.status() == 302, "Harness 登录失败 HTTP {}", r.status());
        let cookie = r
            .headers()
            .get("set-cookie")
            .context("缺少 Harness 会话凭据")?
            .to_str()?
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        Ok(Self {
            client,
            origin,
            cookie,
        })
    }
    pub(crate) fn rpc(&self, method: &str, args: Value) -> Result<Value> {
        self.rpc_bounded(method, args, None)
    }
    fn rpc_bounded(&self, method: &str, args: Value, limit: Option<usize>) -> Result<Value> {
        let reply = self.rpc_reply(method, args, limit);
        // Only a matched RPC rejection proves the host declined the write.
        // Pre-dispatch failures never reach this method.
        let mut result = if method == "workspace/updateEnvironment" {
            reply.context(DirectorySaveUnknown)?
        } else {
            reply?
        };
        ensure!(
            result["ok"] == true,
            "{method} · {}",
            s(&result["error"]["message"])
        );
        Ok(result["value"].take())
    }
    fn rpc_reply(&self, method: &str, args: Value, limit: Option<usize>) -> Result<Value> {
        let id = Uuid::new_v4().to_string();
        let envelope = json!({
            "type": "client-request", "rpcId": id, "method": method,
            "payload": { "args": args }
        });
        let r = self
            .client
            .post(format!("{}/api/{method}", self.origin))
            .header("cookie", &self.cookie)
            .header("origin", &self.origin)
            .timeout(if worker::slow(method) {
                LONG
            } else {
                Duration::from_secs(45)
            })
            .json(&envelope)
            .send()?
            .error_for_status()?;
        let mut response: Value = if let Some(limit) = limit {
            let mut body = Vec::new();
            r.take(limit as u64 + 1).read_to_end(&mut body)?;
            if body.len() > limit {
                return Err(PageTooLarge.into());
            }
            parse(std::str::from_utf8(&body)?)?
        } else {
            parse(&r.text()?)?
        };
        ensure!(
            response["rpcId"] == id
                && response["type"] == "server-response"
                && response["result"]["ok"].is_boolean(),
            "RPC 响应不匹配"
        );
        Ok(response["result"].take())
    }
    // A follow snapshot can be delivered before the host finishes activating
    // the persisted session. Only poll the read-only state, never replay writes.
    fn set_permission(&self, args: Value) -> Result<Value> {
        let id = &args["request"]["sessionId"];
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut delay = Duration::from_millis(20);
        while self.rpc("session/state", json!({"request":{"sessionId":id}}))?["active"] != true {
            ensure!(
                std::time::Instant::now() < deadline,
                "会话尚未激活，访问模式未更改，请重新选择"
            );
            thread::sleep(delay);
            delay = (delay * 2).min(Duration::from_millis(250));
        }
        let requested = args["request"]["preset"].clone();
        let result = self.rpc("permissionPresets/set", args)?;
        ensure!(
            requested.is_string() && result["currentValue"] == requested,
            "服务未确认访问模式，消息未发送"
        );
        Ok(result)
    }
    fn configure(&self, method: &str, args: Value) -> Result<Value> {
        if method == "permissionPresets/set" {
            return self.set_permission(args);
        }
        let v = self.rpc(method, args.clone())?;
        let confirmed = match method {
            "session/selectModel" => ["provider", "model"].iter().all(|key| {
                let expected = &args["request"][*key];
                expected.is_string() && v["selected"][*key] == *expected
            }),
            "agentPresets/select" => v.is_string() && v == args["agentPreset"],
            _ => false,
        };
        ensure!(confirmed, "服务未确认所选模型或预设，消息未发送");
        Ok(v)
    }
    fn older(&self, id: &str, before: u64) -> Result<Page> {
        let mut budget = PAGE;
        loop {
            let request = json!({"address":address(id),"beforeSeq":before,"maxMessages":budget});
            match self.rpc_bounded(
                "session/events",
                json!({"request":request}),
                Some(byte_limit(budget)),
            ) {
                Ok(v) => return Ok(Page::read(&v)),
                Err(e) if e.is::<PageTooLarge>() => budget = smaller(budget)?,
                Err(e) => return Err(e),
            }
        }
    }
    fn prompt(
        &self,
        id: &str,
        text: String,
        file: Option<Attached>,
        request_id: Uuid,
    ) -> Result<Value> {
        let mut content = Vec::new();
        if !text.trim().is_empty() {
            content.push(json!({"type":"text","text":text}));
        }
        if let Some(file) = file {
            content.push(self.attachment(id, &file)?);
        }
        ensure!(!content.is_empty(), "请输入消息或选择文件");
        let result = self.rpc(
            "session/prompt",
            json!({"request":{"sessionId":id,"mode":"queue",
            "requestId":request_id.to_string(),"content":content}}),
        )?;
        ensure!(result["accepted"] == true, "未收到会话入队确认，已保留草稿");
        Ok(result)
    }
    /// The wire form of a file, which comes before the message or the command.
    /// Without it, neither of them is sent.
    fn attachment(&self, id: &str, file: &Attached) -> Result<Value> {
        self.upload(id, file)
            .map_err(|e| NotSent(e.to_string()).into())
    }
    /// The model only sees an image that is sent as one, everything else is
    /// uploaded and named by its receipt.
    fn upload(&self, id: &str, file: &Attached) -> Result<Value> {
        use base64::{Engine, engine::general_purpose::STANDARD};

        let bytes = match &file.content {
            Ok(bytes) => bytes,
            Err(reason) => bail!("附件无法读取，请重新选择 · {reason}"),
        };
        let name = file.name();
        if let Some(format) = image_format(bytes) {
            return Ok(json!({"type":"image","mediaType":format.mime_type(),
                "name":name,"data":STANDARD.encode(bytes)}));
        }
        let args = json!({"agentId":id,"request":{"name":name,"data":STANDARD.encode(bytes)}});
        let upload = self.rpc("fileUploads/upload", args);
        let receipt = upload.and_then(|upload| {
            let receipt = upload["receiptId"].as_str().map(str::to_owned);
            receipt.context("Harness 未返回附件凭据")
        });
        let receipt = receipt.map_err(|e| anyhow!("附件上传失败，未发送 · {e}"))?;
        // That can take a while.
        if let Some(line) = &file.line {
            let (commands, skills) = self
                .names(id, line.runs())
                .map_err(|e| anyhow!("附件已上传，但无法再次核对指令和技能，未发送 · {e}"))?;
            line.check(&commands, &skills)
                .map_err(|reason| anyhow!(reason))?;
        }
        Ok(json!({"type":"file","receiptId":receipt}))
    }
    /// What can have the name in a line. For one that runs, skills do not
    /// matter.
    fn names(&self, id: &str, runs: bool) -> Result<(Vec<Value>, Vec<Value>)> {
        let commands = self.rpc("commands/list", json!({"agentId":id}))?;
        let commands = commands.as_array().cloned().unwrap_or_default();
        let skills = if runs {
            Vec::new()
        } else {
            slash::skills(self.rpc("skills/list", json!({"request":{"sessionId":id}})))?
        };
        Ok((commands, skills))
    }
    /// Save the archive that dsh web offers as a download.
    fn export(&self, session: &str, place: &Place) -> Result<Value> {
        let mut url = Url::parse(&format!("{}/api/session.export", self.origin))?;
        url.query_pairs_mut().append_pair("sessionId", session);
        let mut reply = self
            .client
            .get(url)
            .header("cookie", &self.cookie)
            .header("origin", &self.origin)
            .timeout(LONG)
            .send()?
            .error_for_status()?;
        let path = place.save(&mut reply)?;
        Ok(json!({"path":path.to_string_lossy()}))
    }
    /// Open the authenticated mux. `None` means the caller was cancelled.
    fn mux(&self, limit: usize, cancel: &mut Cancel) -> Result<Option<Socket>> {
        let mut req = format!("ws{}/api/remote.mux", &self.origin[4..]).into_client_request()?;
        req.headers_mut().insert("cookie", self.cookie.parse()?);
        req.headers_mut().insert("origin", self.origin.parse()?);
        let url = Url::parse(&self.origin)?;
        let socket = TcpStream::connect(url.socket_addrs(|| Some(80))?.as_slice())?;
        socket.set_read_timeout(Some(Duration::from_secs(15)))?;
        socket.set_write_timeout(Some(Duration::from_secs(10)))?;
        if !cancel.bind(socket.try_clone()?) {
            return Ok(None);
        }
        let config = tungstenite::protocol::WebSocketConfig::default()
            .max_frame_size(Some(limit))
            .max_message_size(Some(limit));
        let (ws, _) = tungstenite::client::client_with_config(req, socket, Some(config))
            .map_err(|_| anyhow::anyhow!("Harness WebSocket 握手失败"))?;
        Ok(Some(ws))
    }
    fn search(&self, request: &Value, cancel: &mut Cancel) -> Result<crate::search::Page> {
        // Search is a finite stream. Keep the read deadline and a small frame
        // limit, independently of the active conversation and approval peer.
        let mut page = crate::search::Page::default();
        let mut ws = self.mux(2 << 20, cancel)?.context("搜索已取消")?;
        ws.send(open(
            "search",
            "session/searchStream",
            json!({"request":request}),
        ))?;
        loop {
            if page.push(&next_item(&mut ws, "search")?)? {
                return Ok(page);
            }
        }
    }
    // A separate passive peer provides a read-after-write baseline without
    // disturbing the active approval peer or restarting the session stream.
    fn workspace_snapshot(&self, cancel: &mut Cancel) -> Result<Value> {
        let mut ws = self
            .mux(byte_limit(PAGE), cancel)?
            .context("已取消工作区同步")?;
        ws.send(open("snapshot", "workspace/follow", json!({})))?;
        let mut frame = next_item(&mut ws, "snapshot")?;
        let value = &frame["value"];
        // An incomplete response must not be mistaken for a deletion.
        let items = value["items"].as_array().context("缺少工作区列表")?;
        let envs = value["environments"].as_array().context("缺少工作区环境")?;
        ensure!(
            frame["type"] == "baseline"
                && items.len() == envs.len()
                && items.iter().zip(envs).all(|(item, env)| {
                    env["environmentId"].is_string()
                        && item["defaultEnvironmentId"] == env["environmentId"]
                        && env["resources"]
                            .as_array()
                            .is_some_and(|dirs| !dirs.is_empty())
                }),
            "工作区快照无效"
        );
        Ok(frame["value"].take())
    }
    pub(crate) fn socket(&self, limit: usize, cancel: &mut Cancel) -> Result<Option<Socket>> {
        let Some(mut ws) = self.mux(limit, cancel)? else {
            return Ok(None);
        };
        ws.get_mut().set_read_timeout(None)?;
        Ok(Some(ws))
    }
    /// The last record of a running session. The Harness writes down that it
    /// asks for something before it asks, so the history has it up to there.
    /// Without a reply, nobody knows when that is read.
    fn position(&self, id: &str) -> u64 {
        let state = self.rpc("session/state", json!({"request":{"sessionId":id}}));
        let cursor = state.ok().and_then(|state| state["cursor"].as_u64());
        cursor.unwrap_or(u64::MAX)
    }
    /// Forward one subscription until it ends or the caller cancels it.
    fn watch(
        &self,
        method: &str,
        args: Value,
        cancel: &mut Cancel,
        mut each: impl FnMut(Value) -> bool,
    ) -> Result<()> {
        let Some(mut ws) = self.socket(byte_limit(PAGE), cancel)? else {
            return Ok(());
        };
        ws.send(open("watch", method, args))?;
        loop {
            let msg = ws.read()?;
            if msg.is_close() {
                return Ok(());
            }
            if !msg.is_text() {
                continue;
            }
            let mut packet = parse(msg.to_text()?)?;
            if packet["type"] == "error" {
                bail!("{}", s(&packet["error"]["message"]));
            }
            if packet["type"] != "item" || !each(packet["value"].take()) {
                return Ok(());
            }
        }
    }
    fn picture(&self, session: &str, picture: &Picture) -> Result<Preview> {
        use base64::{Engine, engine::general_purpose::STANDARD};

        ensure!(
            picture.width * picture.height <= PIXELS,
            "图片尺寸过大，请通过「打开 Harness」查看"
        );
        let value = self.rpc_bounded(
            "session/attachment",
            json!({"request":{"sessionId":session,"attachment":*picture.reference}}),
            Some(96 << 20),
        )?;
        let format = match s(&value["attachment"]["mediaType"]) {
            "image/png" => ImageFormat::Png,
            "image/jpeg" => ImageFormat::Jpeg,
            "image/webp" => ImageFormat::Webp,
            "image/gif" => ImageFormat::Gif,
            other => bail!("不支持的图片格式 {other}"),
        };
        let bytes = STANDARD.decode(s(&value["data"]))?;
        Preview::read(format, bytes)
    }
    fn listen(
        &self,
        epoch: u64,
        id: &str,
        budget: usize,
        cancel: &mut Cancel,
        tx: &Sender<Update>,
        opened: &Opened,
    ) -> Result<()> {
        let Some(mut ws) = self.mux(byte_limit(budget), cancel)? else {
            return Ok(());
        };
        ws.get_mut().set_read_timeout(None)?;
        if epoch == 0 {
            ws.send(open("events", "$events", json!({})))?;
            ws.send(open("workspaces", "workspace/follow", json!({})))?;
        } else {
            // First, so that nothing changes unseen after the snapshot.
            ws.send(open(
                "projections",
                "session/observeProjections",
                json!({"request":{"sessionId":id}}),
            ))?;
            let request = json!({
                "address": address(id), "maxMessages": budget, "activate":true, "assistantStream": true
            });
            ws.send(open(
                "follow",
                "session/follow",
                json!({"request": request}),
            ))?;
            ws.send(open(
                "state",
                "session/observeState",
                json!({"request":{"sessionId":id}}),
            ))?;
        }
        let mut workspace_stream = String::from("workspaces");
        let mut retries = 0;
        let mut last_retry = std::time::Instant::now();
        loop {
            let msg = ws.read()?;
            if msg.is_close() {
                bail!("服务已关闭连接")
            }
            if !msg.is_text() {
                continue;
            }
            let mut packet = parse(msg.to_text()?)?;
            match s(&packet["type"]) {
                "error" | "end" if epoch == 0 && packet["streamId"] == workspace_stream => {
                    if tx.send_blocking(Update::WorkspaceOffline).is_err() {
                        return Ok(());
                    }
                    if last_retry.elapsed() > Duration::from_secs(30) {
                        retries = 0;
                    }
                    ensure!(retries < 3, "工作区订阅中断，请重新连接");
                    retries += 1;
                    last_retry = std::time::Instant::now();
                    workspace_stream = format!("workspaces-{}", Uuid::new_v4());
                    ws.send(open(&workspace_stream, "workspace/follow", json!({})))?;
                    continue;
                }
                // The conversation stays usable without live plugin state.
                "error" | "end" if packet["streamId"] == "projections" => continue,
                "error" => bail!(
                    "{} · {}",
                    s(&packet["streamId"]),
                    s(&packet["error"]["message"])
                ),
                "end" => bail!("订阅已结束"),
                "item" => (),
                _ => continue,
            }
            let mut v = packet["value"].take();
            let update = match s(&packet["streamId"]) {
                "events" => {
                    let open = opened.lock().unwrap();
                    if v["type"] != "waterfall" || v["agentId"] != *open {
                        // Still locked, so this is there before the history of
                        // a session that is opened now.
                        if tx.send_blocking(Update::Interaction(v)).is_err() {
                            return Ok(());
                        }
                        continue;
                    }
                    let id = open.clone();
                    drop(open);
                    v["position"] = json!(self.position(&id));
                    Update::Interaction(v)
                }
                stream if epoch == 0 && stream == workspace_stream => Update::Workspace(v),
                "state" => Update::State(epoch, v),
                "projections" => {
                    let mut values = json!({});
                    for change in v["changes"].as_array_mut().into_iter().flatten() {
                        let key = s(&change["key"]).to_owned();
                        if PROJECTIONS.contains(&key.as_str()) {
                            values[key] = change["val"].take();
                        }
                    }
                    if values.as_object().is_some_and(serde_json::Map::is_empty) {
                        continue;
                    }
                    let seq = v["seq"].as_u64().unwrap_or_default();
                    Update::Projections(epoch, seq, values)
                }
                "follow" => match s(&v["type"]) {
                    "snapshot" => Update::Snapshot(epoch, Timeline::snapshot(&v), {
                        let p = &mut v["projections"]["values"];
                        let mut values = json!({"model":p["modelSelection"]["next"],"permission":p["permissions"]["currentValue"],"mode":p["agentPreset"]});
                        for key in PROJECTIONS {
                            values[key] = p[key].take();
                        }
                        values["asOf"] = v["projections"]["asOfSeq"].take();
                        values
                    }),
                    "assistant-stream" => Update::Delta(epoch, v["frame"].take()),
                    "event" => {
                        let e = &v["event"];
                        let batch = Batch::read(e);
                        let kind = s(&e["type"]);
                        let meta = if matches!(
                            kind,
                            "session/title"
                                | "model/selection"
                                | "permission/preset"
                                | "agent-preset/selected"
                        ) {
                            e["data"].clone()
                        } else {
                            Value::Null
                        };
                        Update::Event(
                            epoch,
                            e["seq"].as_u64().context("无事件序号")?,
                            kind.into(),
                            batch,
                            meta,
                        )
                    }
                    _ => continue,
                },
                _ => continue,
            };
            if tx.send_blocking(update).is_err() {
                return Ok(());
            }
        }
    }
}
/// Time for work that builds, installs or asks a model.
const LONG: Duration = Duration::from_secs(900);
/// Session state that plugins publish and this client follows.
pub const PROJECTIONS: [&str; 4] = ["actionCards", "inbox", "userQuestions", "plan"];

const ATTACHMENT: u64 = 16 * 1024 * 1024;
pub fn read_file(path: &Path) -> Result<Vec<u8>> {
    ensure!(path.is_file(), "附件不存在或不是普通文件");
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(ATTACHMENT + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= ATTACHMENT,
        "原生附件上传上限为 16 MiB"
    );
    Ok(bytes)
}
/// The formats a Harness accepts as an image, told by content, not by name.
pub fn image_format(bytes: &[u8]) -> Option<ImageFormat> {
    Some(match bytes {
        [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, ..] => ImageFormat::Png,
        [0xff, 0xd8, 0xff, ..] => ImageFormat::Jpeg,
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => ImageFormat::Gif,
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => ImageFormat::Webp,
        _ => return None,
    })
}
pub(crate) type Socket = tungstenite::WebSocket<TcpStream>;
pub(crate) fn open(stream: &str, method: &str, args: Value) -> Message {
    Message::text(
        json!({"type":"open","streamId":stream,"endpoint":method,"payload":{"args":args}})
            .to_string(),
    )
}

// Finite reads on a dedicated passive connection keep the socket deadline.
fn next_item(ws: &mut tungstenite::WebSocket<TcpStream>, stream: &str) -> Result<Value> {
    loop {
        let msg = ws.read()?;
        ensure!(!msg.is_close(), "Harness 连接已关闭");
        if !msg.is_text() {
            continue;
        }
        let mut packet = parse(msg.to_text()?)?;
        if packet["streamId"] == stream {
            match s(&packet["type"]) {
                "item" => return Ok(packet["value"].take()),
                "end" | "error" => bail!("Harness 订阅提前结束"),
                _ => (),
            }
        }
    }
}
#[derive(Debug)]
pub struct DirectorySaveUnknown;
impl DirectorySaveUnknown {
    pub const MESSAGE: &str = "工作区目录保存结果未知，请核对目录后再编辑";
}
impl std::fmt::Display for DirectorySaveUnknown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(Self::MESSAGE)
    }
}

/// Nothing was sent, for this reason. A draft can go again as it is.
#[derive(Debug)]
pub struct NotSent(pub String);
impl std::fmt::Display for NotSent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for NotSent {}
#[derive(Debug)]
struct PageTooLarge;
impl std::fmt::Display for PageTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("单条记录或活动回复超过 64 MiB，请通过「打开 Harness」查看")
    }
}
impl std::error::Error for PageTooLarge {}
fn byte_limit(messages: usize) -> usize {
    if messages == 1 { 64 << 20 } else { 16 << 20 }
}
fn smaller(messages: usize) -> Result<usize> {
    if messages <= 1 {
        return Err(PageTooLarge.into());
    }
    Ok((messages / 4).max(1))
}

/// The session whose history is read. Requests come over another connection.
/// One for this session says up to where it has to be read. One that came
/// before the session was opened needs nothing, its history has all of it.
pub(crate) type Opened = Mutex<String>;

pub fn address(id: &str) -> Value {
    json!({"kind":"session","sessionId":id})
}

// Cancelling shuts down the blocking socket, including one still in a handshake.
#[derive(Default, Clone)]
pub(crate) struct Cancel {
    stopped: tokio_util::sync::CancellationToken,
    socket: Arc<Mutex<Option<TcpStream>>>,
}
impl Cancel {
    fn bind(&mut self, socket: TcpStream) -> bool {
        let mut guard = self.socket.lock().unwrap();
        if self.stopped.is_cancelled() {
            return false;
        }
        *guard = Some(socket);
        true
    }
    pub(crate) fn stopped(&self) -> bool {
        self.stopped.is_cancelled()
    }
    pub(crate) fn stop(&self) {
        self.stopped.cancel();
        if let Some(socket) = self.socket.lock().unwrap().take() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
}

pub enum Update {
    Ready(String),
    Failed(String),
    Disconnected(u64, String),
    Response(&'static str, u64, Result<Value>),
    Older(u64, u64, Result<Page>),
    Search(u64, Result<crate::search::Page>),
    Snapshot(u64, Timeline, Value),
    Event(u64, u64, String, Batch, Value),
    /// Changed state of plugins, with the record that changed it.
    Projections(u64, u64, Value),
    /// One item of a [`Job::Watch`] subscription, or its end.
    Watched(String, Option<Value>),
    Picture(Arc<str>, Result<Preview>),
    /// The reply to a [`Job::Long`], with the subject that it was sent for.
    /// By then, the user may have moved on to something else.
    Long(String, &'static str, Result<Value>),
    Delta(u64, Value),
    State(u64, Value),
    Interaction(Value),
    Workspace(Value),
    WorkspaceOffline,
    WorkspaceSnapshot(u64, Result<Value>),
    WorkspaceBarrier(mpsc::Sender<()>),
    Answered(String, String, Result<Value>),
}
pub enum Job {
    Call(&'static str, u64, Value),
    CheckWorkspace(u64),
    Directories(crate::workspace::DirectoryWrite),
    Older(u64, String, u64),
    Search(u64, Value),
    Follow(u64, String),
    Begin(u64, Value, Option<(String, String)>, String),
    Prompt(u64, String, String, Option<Attached>, Uuid),
    /// Subscribe under a key. A second watch with the key replaces the first.
    Watch(String, &'static str, Value),
    Unwatch(String),
    Picture(String, Picture),
    /// A request that may take minutes, or whose reply has to find what it
    /// belongs to: subject, method, arguments and the file it sends. It holds
    /// back nothing else.
    Long(String, &'static str, Value, Option<Attached>),
    /// Save the log of a session where the user wants it. Like a
    /// [`Job::Long`], but the reply is a file.
    Export(String, String, Place),
}
/// Drop secret fields. The Harness already redacts them, but the client must
/// not depend on that before it draws or logs a value.
fn redact(schema: &Value, node: &Value, value: &mut Value) {
    let node = &schema["refs"][node.to_string().trim_matches('"')];
    if node["meta"]["role"] == "secret" {
        *value = Value::Null;
        return;
    }
    // A tuple has a schema for each place.
    if node["type"] == "tuple" {
        let parts = node["list"].as_array().into_iter().flatten();
        let items = value.as_array_mut().into_iter().flatten();
        parts
            .zip(items)
            .for_each(|(part, item)| redact(schema, part, item));
        return;
    }
    // Nobody says which alternative of a union a value belongs to.
    for part in node["list"].as_array().into_iter().flatten() {
        redact(schema, part, value);
    }
    if node["type"] == "transform" {
        return redact(schema, &node["inner"], value);
    }
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                let inner = if node["type"] == "dict" {
                    &node["inner"]
                } else {
                    &node["dict"][key]
                };
                redact(schema, inner, value);
            }
        }
        Value::Array(items) => {
            for item in items {
                redact(schema, &node["inner"], item);
            }
        }
        _ => (),
    }
}
// Discard server-only metadata before handing responses to the UI.
fn project_response(method: &str, data: &mut Value) {
    match method {
        "settings/describe" => {
            let writable = data["writable"] == true;
            for x in data["namespaces"].as_array_mut().into_iter().flatten() {
                project_settings(x, writable);
            }
        }
        "settings/mutate" => project_settings(data, true),
        "session/projections" => {
            let mut values = json!({"asOf":data["asOfSeq"]});
            for key in PROJECTIONS {
                values[key] = data["values"][key].take();
            }
            *data = values;
        }
        "settings/update" => *data = Value::Null,
        "session/list" => {
            for x in data["items"].as_array_mut().into_iter().flatten() {
                let p = &x["projections"]["values"];
                *x = json!({
                   "sessionId":x["sessionId"],"title":p["title"],"cwd":x["cwd"],
                    "running":x["running"],"origin":x["origin"],"agentPreset":p["agentPreset"]
                });
            }
        }
        _ => (),
    }
}
fn project_settings(x: &mut Value, writable: bool) {
    let schema = x["schema"].take();
    let root = schema["uid"].clone();
    for layer in ["value", "base", "user"] {
        redact(&schema, &root, &mut x[layer]);
    }
    *x = json!({
        "ns":x["ns"],"enabled":x["value"]["enabled"].as_bool(),
        "writable":writable && x["revision"].is_u64(),
        "applies":x["applies"],"revision":x["revision"],
        "value":x["value"],"base":x["base"],"user":x["user"],
        "secrets":x["secrets"],"autoGenerate":x["autoGenerate"],"schema":schema
    });
}
#[path = "plugins.rs"]
mod plugins;
#[path = "worker.rs"]
mod worker;
pub use worker::{setting, start};

fn execute(api: &Api, job: Job, tx: &Sender<Update>) -> Update {
    match job {
        Job::Follow(..)
        | Job::Search(..)
        | Job::CheckWorkspace(..)
        | Job::Watch(..)
        | Job::Unwatch(..) => {
            unreachable!("streams are handled by the dispatcher")
        }
        Job::Directories(write) => Update::Response(
            "workspace/updateEnvironment",
            0,
            worker::directory_request(write, tx)
                .and_then(|args| api.rpc("workspace/updateEnvironment", args)),
        ),
        Job::Picture(session, picture) => {
            let result = api.picture(&session, &picture);
            Update::Picture(picture.id, result)
        }
        Job::Long(subject, method, mut args, file) => {
            let run = || {
                if let Some(file) = file {
                    let receipt = api.attachment(s(&args["agentId"]), &file)?;
                    args["submittedAttachments"] = json!([receipt]);
                }
                api.rpc(method, args)
            };
            let mut result = run();
            if let Ok(data) = &mut result {
                project_response(method, data);
            }
            Update::Long(subject, method, result)
        }
        Job::Export(subject, session, place) => {
            let result = api.export(&session, &place);
            Update::Long(subject, "session.export", result)
        }
        Job::Prompt(epoch, id, text, file, request_id) => Update::Response(
            "session/prompt",
            epoch,
            api.prompt(&id, text, file, request_id),
        ),
        Job::Begin(epoch, request, model, permission) => {
            // Never submit the first prompt if one of the requested
            // session options was rejected by the host.
            let begin = || -> Result<Value> {
                let data = api.rpc("session/create", json!({"request":request}))?;
                let id = data["sessionId"].as_str().context("未返回会话 ID")?;
                if let Some(preset) = request.get("agentPreset") {
                    ensure!(
                        preset.is_string() && data["agentPreset"] == *preset,
                        "服务未确认所选预设，消息未发送"
                    );
                }
                if let Some((provider, model)) = model {
                    api.configure(
                        "session/selectModel",
                        json!({"request":{"sessionId":id,"provider":provider,"model":model}}),
                    )?;
                }
                if !permission.is_empty() {
                    api.set_permission(json!({"request":{"sessionId":id,"preset":permission}}))?;
                }
                Ok(data)
            };
            Update::Response("session/create", epoch, begin())
        }

        Job::Older(epoch, id, before) => Update::Older(epoch, before, api.older(&id, before)),
        Job::Call("$events/result", _, args) => {
            let client = s(&args["clientId"]).to_owned();
            let event = s(&args["eventId"]).to_owned();
            Update::Answered(client, event, api.rpc("$events/result", args))
        }
        Job::Call(method @ "pluginManager/listPlugins", epoch, _) => {
            Update::Response(method, epoch, api.plugins())
        }
        Job::Call(method, epoch, args) => {
            let mut result = if worker::setting(method) {
                api.configure(method, args)
            } else {
                api.rpc(method, args)
            };
            if let Ok(data) = &mut result {
                project_response(method, data);
            }
            Update::Response(method, epoch, result)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn execute(api: &Api, job: Job) -> Update {
        let (tx, _rx) = async_channel::unbounded();
        super::execute(api, job, &tx)
    }
    use crate::{
        slash::{Line, What},
        terminal::{Link, Signal},
    };
    use std::{io::Write, sync::mpsc};
    #[test]
    fn settings_keep_their_schema_but_never_a_secret() {
        let secret = json!({"type":"string","meta":{"role":"secret"}});
        let schema = json!({"uid":1,"refs":{
            "1":{"type":"object","dict":{"enabled":2,"key":3,"servers":4}},
            "2":{"type":"boolean"},"3":secret,"4":{"type":"dict","inner":5},
            "5":{"type":"object","dict":{"token":3,"tags":6}},"6":{"type":"array","inner":3}
        }});
        let value = json!({"enabled":true,"key":"leak","servers":{"a":{"token":"leak","tags":["leak"],"url":"kept"}}});
        let mut data = json!({"writable":true,"namespaces":[{
            "ns":"provider","revision":7,"applies":"live","schema":schema,"unknown":"leak",
            "user":value,"base":value,"value":value,"secrets":[{"path":["key"],"set":true}]
        }]});
        project_response("settings/describe", &mut data);
        let item = &data["namespaces"][0];
        assert!(!item.to_string().contains("leak"), "{item}");
        assert_eq!(item["value"]["servers"]["a"]["url"], "kept");
        assert_eq!(item["secrets"][0]["set"], true);
        assert_eq!(
            (&item["enabled"], &item["writable"]),
            (&json!(true), &json!(true))
        );
        assert_eq!(item["schema"]["refs"]["2"]["type"], "boolean");
        // A value can be an alternative of a union, or the input of a transform.
        let schema = json!({"uid":1,"refs":{
            "1":{"type":"object","dict":{"any":2,"made":6}},"2":{"type":"union","list":[4,5]},
            "4":{"type":"string"},"5":{"type":"object","dict":{"token":3,"url":4}},"3":secret,
            "6":{"type":"transform","inner":5}
        }});
        // Each place of a tuple has its own schema.
        let pair = json!({"uid":1,"refs":{
            "1":{"type":"object","dict":{"pair":2,"any":6}},"2":{"type":"tuple","list":[3,4,5]},
            "3":{"type":"string"},"4":{"type":"object","dict":{"token":5}},"5":secret,
            "6":{"type":"union","list":[3,2]}
        }});
        let value = json!(["kept",{"token":"leak"},"leak"]);
        let value = json!({"pair":value,"any":value});
        let mut data = json!({"revision":1,"schema":pair,"value":value,"base":value,"user":value});
        project_response("settings/mutate", &mut data);
        let hidden = json!(["kept",{"token":null},null]);
        assert_eq!(data["value"], json!({"pair":hidden,"any":hidden}));
        let part = json!({"token":"leak","url":"kept"});
        let value = json!({"any":part,"made":part});
        let mut data =
            json!({"revision":1,"schema":schema,"value":value,"base":value,"user":value});
        project_response("settings/mutate", &mut data);
        assert!(!data.to_string().contains("leak"), "{data}");
        assert_eq!(
            data["value"],
            json!({"any":{"token":null,"url":"kept"},"made":{"token":null,"url":"kept"}})
        );
    }
    #[test]
    fn images_are_told_by_their_content() {
        let kind = |bytes: &[u8]| image_format(bytes).map(ImageFormat::mime_type);
        assert_eq!(kind(b"\x89PNG\r\n\x1a\n...."), Some("image/png"));
        assert_eq!(kind(b"\xff\xd8\xff\xe0"), Some("image/jpeg"));
        assert_eq!(kind(b"GIF89a"), Some("image/gif"));
        assert_eq!(kind(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        // Neither a name nor a similar start makes an image.
        for other in [&b"RIFF\0\0\0\0WAVE"[..], b"\x89PNG", b"<svg/>", b"GIF", b""] {
            assert_eq!(kind(other), None);
        }
    }
    #[test]
    fn bounded_adaptive_history() {
        let mut n = PAGE;
        for expected in [8, 2, 1] {
            n = smaller(n).unwrap();
            assert_eq!(n, expected);
        }
        assert_eq!(byte_limit(1), 64 << 20);
        assert!(smaller(1).is_err());
    }
    /// The path and the body of a request.
    fn request(stream: &TcpStream) -> (String, Value) {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            assert!(reader.read_line(&mut head).unwrap() > 0);
        }
        let length = head.lines().find_map(|line| {
            let (name, value) = line.split_once(": ")?;
            name.eq_ignore_ascii_case("content-length").then_some(value)
        });
        let mut body = vec![0; length.map_or(0, |length| length.parse().unwrap())];
        reader.read_exact(&mut body).unwrap();
        let body = serde_json::from_slice(&body).unwrap_or_default();
        (head.split(' ').nth(1).unwrap().to_owned(), body)
    }
    /// A Harness that answers every request with the reply for its path and
    /// body.
    fn serve(answer: impl Fn(&str, Value, &mut TcpStream) + Send + Sync + 'static) -> Api {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let answer = Arc::new(answer);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let (mut stream, answer) = (stream.unwrap(), answer.clone());
                thread::spawn(move || {
                    let (path, body) = request(&stream);
                    answer(&path, body, &mut stream);
                });
            }
        });
        Api {
            client: Client::builder().no_proxy().build().unwrap(),
            origin,
            cookie: "test".into(),
        }
    }
    /// The next thing that comes. A test fails when nothing does.
    fn soon<T>(mut next: impl FnMut() -> Option<T>) -> T {
        let started = std::time::Instant::now();
        loop {
            if let Some(next) = next() {
                return next;
            }
            assert!(started.elapsed() < Duration::from_secs(10), "nothing came");
            thread::sleep(Duration::from_millis(1));
        }
    }
    fn head(length: usize) -> String {
        format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n")
    }
    /// The reply to a request with this body.
    fn reply(body: &Value, result: Value) -> String {
        let reply = json!({"type":"server-response","rpcId":body["rpcId"],"result":result});
        let reply = reply.to_string();
        head(reply.len()) + &reply
    }
    /// The reply to a login.
    const WELCOME: &str = "HTTP/1.1 302 Found\r\nSet-Cookie: a=b\r\nContent-Length: 0\r\n\
                           Connection: close\r\n\r\n";
    type Mux = tungstenite::WebSocket<TcpStream>;
    /// The address of a Harness that lets everybody in, and its connections for
    /// subscriptions. Record 41 is the last one of each session.
    fn gateway() -> (String, impl Fn() -> Mux) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/?token=test", listener.local_addr().unwrap());
        let (tx, muxes) = mpsc::channel();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let (mut stream, tx) = (stream.unwrap(), tx.clone());
                let wait = Some(Duration::from_secs(10));
                stream.set_read_timeout(wait).unwrap();
                thread::spawn(move || {
                    let mut start = [0; 9];
                    while stream.peek(&mut start).unwrap() < start.len() {}
                    if start == *b"GET /api/" {
                        let _ = tx.send(tungstenite::accept(stream).unwrap());
                        return;
                    }
                    let (path, body) = request(&stream);
                    let reply = match path.starts_with("/connect?") {
                        true => WELCOME.to_owned(),
                        false => reply(&body, json!({"ok":true,"value":{"cursor":41}})),
                    };
                    stream.write_all(reply.as_bytes()).unwrap();
                });
            }
        });
        let next = move || muxes.recv_timeout(Duration::from_secs(10)).unwrap();
        (url, next)
    }
    fn tell(ws: &mut Mux, packet: Value) {
        ws.send(Message::text(packet.to_string())).unwrap();
    }
    fn told(ws: &mut Mux) -> Value {
        serde_json::from_str(ws.read().unwrap().to_text().unwrap()).unwrap()
    }
    /// Whether the client closed it. It does not say so before.
    fn closed(mut ws: Mux) -> bool {
        use std::io::ErrorKind::{TimedOut, WouldBlock};
        match ws.read() {
            Err(tungstenite::Error::Io(e)) => !matches!(e.kind(), TimedOut | WouldBlock),
            other => other.is_err(),
        }
    }
    /// A folder that is removed at the end of a test.
    struct Folder(PathBuf);
    impl Folder {
        fn new() -> Self {
            let folder = env::temp_dir().join(format!("dsh-test-{}", Uuid::new_v4()));
            std::fs::create_dir(&folder).unwrap();
            Self(folder)
        }
        /// By name. What is not done yet is in a folder of its own.
        fn files(&self) -> Vec<(String, String)> {
            let files = |folder| std::fs::read_dir(folder).into_iter().flatten().flatten();
            let all = files(self.0.clone()).flat_map(|file| {
                let inner = files(file.path());
                std::iter::once(file).chain(inner)
            });
            let mut all: Vec<_> = all
                .filter_map(|file| {
                    let name = file.file_name().into_string().unwrap();
                    Some((name, std::fs::read_to_string(file.path()).ok()?))
                })
                .collect();
            all.sort();
            all
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    /// The snapshot and later changes come from two streams. A change in
    /// between must reach one of them.
    #[test]
    fn plugin_state_is_watched_before_the_snapshot() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let api = Api {
            client: Client::new(),
            origin: format!("http://{}", listener.local_addr().unwrap()),
            cookie: "test".into(),
        };
        let (tx, updates) = async_channel::bounded(8);
        let client = thread::spawn(move || {
            let mut cancel = Cancel::default();
            api.listen(1, "session", PAGE, &mut cancel, &tx, &Opened::default())
        });
        let mut ws = tungstenite::accept(listener.accept().unwrap().0).unwrap();
        let mut order = Vec::new();
        for _ in 0..3 {
            let open = ws.read().unwrap();
            let open: Value = serde_json::from_str(open.to_text().unwrap()).unwrap();
            order.push(s(&open["endpoint"]).to_owned());
        }
        // Both name the record that their values belong to.
        let plan = json!({"key":"plan","val":{"active":true}});
        let change = json!({"type":"projection","seq":20,"changes":[plan]});
        let snapshot =
            json!({"type":"snapshot","records":[],"projections":{"asOfSeq":19,"values":{}}});
        for (stream, value) in [("projections", change), ("follow", snapshot)] {
            let item = json!({"type":"item","streamId":stream,"value":value});
            ws.send(Message::text(item.to_string())).unwrap();
        }
        ws.close(None).unwrap();
        assert!(client.join().unwrap().is_err());
        let Ok(Update::Projections(1, 20, values)) = updates.try_recv() else {
            panic!("the change lost its record")
        };
        assert_eq!(values, json!({"plan":{"active":true}}));
        let Ok(Update::Snapshot(1, _, model)) = updates.try_recv() else {
            panic!("the snapshot is missing")
        };
        assert_eq!((&model["asOf"], &model["plan"]), (&json!(19), &Value::Null));
        let at = |name: &str| order.iter().position(|open| open == name).unwrap();
        assert!(at("session/observeProjections") < at("session/follow"));
    }
    /// The Harness cuts some texts after a number of UTF-16 units, such as those
    /// of its `turnOutline`, which every snapshot has. Half of an emoji is left
    /// then, and `JSON.stringify` writes that down as its number.
    #[test]
    fn half_an_emoji_ends_no_connection() {
        let brings = |ws: &mut Mux, stream: &str, value: &str| {
            let item = format!(r#"{{"type":"item","streamId":"{stream}","value":{value}}}"#);
            ws.send(Message::text(item)).unwrap();
        };
        let (url, mux) = gateway();
        let (tx, updates) = async_channel::unbounded();
        let start = url.clone();
        let jobs = worker::start_at(move || Ok(start), tx);
        let update = || soon(|| updates.try_recv().ok());
        assert!(matches!(update(), Update::Ready(_)));
        let mut events = mux();
        brings(
            &mut events,
            "events",
            r#"{"type":"waterfall","a":"\ud83c"}"#,
        );
        assert!(matches!(update(), Update::Interaction(v) if v["a"] == "\u{fffd}"));
        jobs.send(Job::Follow(1, "session".into())).unwrap();
        let mut history = mux();
        let outline = r#"{"turnOutline":[{"turn":1,"prompt":"a\ud83c…"}]}"#;
        let state = format!(r#"{{"asOfSeq":1,"values":{outline}}}"#);
        let snapshot = format!(r#"{{"type":"snapshot","records":[],"projections":{state}}}"#);
        brings(&mut history, "follow", &snapshot);
        assert!(matches!(update(), Update::Snapshot(..)));
        let watch = Job::Watch("key".into(), "userQuestions/attachWait", json!({}));
        jobs.send(watch).unwrap();
        let mut watched = mux();
        brings(&mut watched, "watch", r#""\ud83c""#);
        assert!(matches!(update(), Update::Watched(_, Some(v)) if v == "\u{fffd}"));
        // The model can have given a terminal its name.
        let (_link, signals) = Link::open(url, "session".into());
        let signal = || soon(|| signals.try_recv().ok());
        assert!(matches!(signal(), Signal::Reply(..)));
        let mut terminals = mux();
        brings(&mut terminals, "roster", r#"[{"title":"\ud83c"}]"#);
        assert!(matches!(signal(), Signal::Item(_, v) if v[0]["title"] == "\u{fffd}"));
        // The same for what is asked for, such as older messages.
        let api = serve(|_, body, stream| {
            let records = json!({"ok":true,"value":{"records":["HALF…"]}});
            let reply = reply(&body, records).replace("HALF", r"\ud83c");
            let text = reply.split_once("\r\n\r\n").unwrap().1;
            let _ = stream.write_all((head(text.len()) + text).as_bytes());
        });
        for limit in [None, Some(1000)] {
            let page = api.rpc_bounded("session/page", json!({}), limit).unwrap();
            assert_eq!(page["records"][0], "\u{fffd}…");
        }
    }
    /// The history comes over another connection. A request for the open session
    /// says up to where it has to be read. Any other one is there before the
    /// history of its session is asked for.
    #[test]
    fn a_request_says_how_far_the_history_was() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let api = Api {
            client: Client::builder().no_proxy().build().unwrap(),
            origin: format!("http://{}", listener.local_addr().unwrap()),
            cookie: "test".into(),
        };
        let opened = Arc::new(Opened::new("open".into()));
        let (tx, updates) = async_channel::bounded(1);
        thread::spawn({
            let opened = opened.clone();
            move || api.listen(0, "", PAGE, &mut Cancel::default(), &tx, &opened)
        });
        listener.set_nonblocking(true).unwrap();
        let connection = || {
            let (stream, _) = soon(|| listener.accept().ok());
            stream.set_nonblocking(false).unwrap();
            stream
        };
        let mut ws = tungstenite::accept(connection()).unwrap();
        let mut ask = |agent: &str| {
            let event = json!({"type":"waterfall","event":"approval/request","agentId":agent});
            let item = json!({"type":"item","streamId":"events","value":event});
            ws.send(Message::text(item.to_string())).unwrap();
        };
        let next = || match soon(|| updates.try_recv().ok()) {
            Update::Interaction(v) => v["position"].clone(),
            _ => panic!("something else came"),
        };
        ask("other");
        assert_eq!(next(), Value::Null);
        for (result, position) in [
            (json!({"ok":true,"value":{"cursor":41}}), 41),
            (json!({"ok":false,"error":{"message":"gone"}}), u64::MAX),
        ] {
            ask("open");
            let mut state = connection();
            let (path, body) = request(&state);
            assert_eq!(path, "/api/session/state");
            assert_eq!(body["payload"]["args"]["request"]["sessionId"], "open");
            // Another session can be opened meanwhile.
            drop(opened.try_lock().unwrap());
            state.write_all(reply(&body, result).as_bytes()).unwrap();
            assert_eq!(next(), position);
        }
        // There is no room for the second one.
        ask("other");
        ask("other");
        let mut locked = 0;
        soon(|| {
            let free = opened.try_lock().is_ok();
            locked = if free { 0 } else { locked + 1 };
            (locked == 20).then_some(())
        });
        assert_eq!([next(), next()], [Value::Null, Value::Null]);
    }
    /// A terminal gets its size as soon as it is attached, and the Harness
    /// ends one that gets more than its settings allow.
    #[test]
    fn a_terminal_waits_for_the_limits_of_the_harness() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/?token=test", listener.local_addr().unwrap());
        let (tx, connections) = mpsc::channel();
        thread::spawn(move || listener.incoming().for_each(|new| tx.send(new).unwrap()));
        let wait = |millis| Some(Duration::from_millis(millis));
        let next = || {
            connections
                .recv_timeout(wait(5000).unwrap())
                .unwrap()
                .unwrap()
        };
        // Without them, there is no terminal that would be ended later.
        let refused = json!({"ok":false,"error":{"message":"refused"}});
        for result in [json!({"ok":true,"value":{"maxCols":60}}), refused] {
            let (link, signals) = Link::open(url.clone(), "test".into());
            let mut login = next();
            assert!(request(&login).0.starts_with("/connect?"));
            login.write_all(WELCOME.as_bytes()).unwrap();
            let mut ws = tungstenite::accept(next()).unwrap();
            let mut asked = next();
            let (path, body) = request(&asked);
            assert_eq!(path, "/api/terminal/environment");
            ws.get_mut().set_read_timeout(wait(100)).unwrap();
            assert!(ws.read().is_err(), "the terminals were asked for too early");
            let reply = reply(&body, result.clone());
            asked.write_all(reply.as_bytes()).unwrap();
            ws.get_mut().set_read_timeout(wait(5000)).unwrap();
            match signals.recv_blocking().unwrap() {
                Signal::Reply("terminal/environment", _, Ok(limits)) => {
                    assert_eq!(result, json!({"ok":true,"value":limits}));
                    assert_eq!(told(&mut ws)["endpoint"], "terminal/watch");
                }
                Signal::Lost(reason) => {
                    assert!(
                        result["ok"] == false && reason.contains("refused"),
                        "{reason}"
                    );
                    drop(link);
                    assert!(closed(ws));
                }
                _ => panic!("the limits are missing"),
            }
        }
    }
    /// What a subscription brings has its key, and so has its end. Another one
    /// can come after it, or take its place.
    #[test]
    fn a_subscription_can_end_and_start_again() {
        let (url, mux) = gateway();
        let (tx, updates) = async_channel::unbounded();
        let jobs = worker::start_at(move || Ok(url), tx);
        let next = || match soon(|| updates.try_recv().ok()) {
            Update::Ready(_) => ("ready".into(), None),
            Update::Watched(key, value) => (key, value),
            _ => panic!("something else came"),
        };
        assert_eq!(next().0, "ready");
        let _events = mux();
        let method = "userQuestions/attachWait";
        let watch = |key: &str| {
            let args = json!({"callId":key});
            let job = Job::Watch(key.into(), method, args.clone());
            jobs.send(job).unwrap();
            let mut ws = mux();
            let open = json!({"type":"open","streamId":"watch","endpoint":method,
                "payload":{"args":args}});
            assert_eq!(told(&mut ws), open);
            ws
        };
        let brings = |ws: &mut Mux, key: &str, value: u64| {
            tell(ws, json!({"type":"item","streamId":"watch","value":value}));
            assert_eq!(next(), (key.to_owned(), Some(json!(value))));
        };
        let gone = json!({"message":"gone"});
        for end in [
            json!({"type":"end","streamId":"watch"}),
            json!({"type":"error","streamId":"watch","error":gone}),
        ] {
            let mut ws = watch("a");
            brings(&mut ws, "a", 1);
            brings(&mut ws, "a", 2);
            tell(&mut ws, end);
            assert_eq!(next(), ("a".to_owned(), None));
        }
        // One that is not needed any more says nothing, not even that it ended.
        let (old, mut other) = (watch("a"), watch("b"));
        let mut new = watch("a");
        assert!(closed(old));
        brings(&mut new, "a", 3);
        brings(&mut other, "b", 4);
        jobs.send(Job::Unwatch("a".into())).unwrap();
        assert!(closed(new));
        brings(&mut other, "b", 5);
        drop(jobs);
        assert!(closed(other));
        assert!(updates.try_recv().is_err());
    }
    /// Only the worker knows at once which session is open.
    #[test]
    fn a_request_is_placed_in_the_session_that_is_open() {
        let (url, mux) = gateway();
        let (tx, updates) = async_channel::unbounded();
        let jobs = worker::start_at(move || Ok(url), tx);
        assert!(matches!(soon(|| updates.try_recv().ok()), Update::Ready(_)));
        let mut events = mux();
        let mut asked = |agent: &str| {
            let event = json!({"type":"waterfall","event":"approval/request","agentId":agent});
            tell(
                &mut events,
                json!({"type":"item","streamId":"events","value":event}),
            );
            match soon(|| updates.try_recv().ok()) {
                Update::Interaction(v) => v["position"].clone(),
                _ => panic!("something else came"),
            }
        };
        assert_eq!(asked("a"), Value::Null);
        // Keep each connection open: closing one tells the worker that the
        // subscription ended, and that update could arrive during the next ask.
        let mut histories = Vec::new();
        for (open, other) in [("a", "b"), ("b", "a")] {
            jobs.send(Job::Follow(1, open.into())).unwrap();
            histories.push(mux());
            assert_eq!((asked(open), asked(other)), (json!(41), Value::Null));
        }
    }
    /// What is typed goes to the stream that the terminal was attached by.
    #[test]
    fn a_terminal_is_attached_by_its_own_stream() {
        let (url, mux) = gateway();
        let (link, signals) = Link::open(url, "session".into());
        let next = || soon(|| signals.try_recv().ok());
        assert!(matches!(
            next(),
            Signal::Reply("terminal/environment", _, Ok(_))
        ));
        let mut ws = mux();
        let open = |stream: &str, method: &str, args: Value| json!({"type":"open","streamId":stream,"endpoint":method,"payload":{"args":args}});
        let roster = open("roster", "terminal/watch", json!({"sessionId":"session"}));
        assert_eq!(told(&mut ws), roster);
        let target = json!({"agentId":"session","id":"terminal"});
        link.subscribe("attach-1", "terminal/attach", target.clone());
        link.items("attach-1", vec![json!({"data":"ls"}), json!({"data":"\r"})]);
        link.unsubscribe("attach-1");
        assert_eq!(told(&mut ws), open("attach-1", "terminal/attach", target));
        for data in ["ls", "\r"] {
            let input = json!({"type":"item","streamId":"attach-1","value":{"data":data}});
            assert_eq!(told(&mut ws), input);
        }
        assert_eq!(
            told(&mut ws),
            json!({"type":"cancel","streamId":"attach-1"})
        );
        // And what the program writes comes by the same one.
        for (kind, reason) in [("item", None), ("end", Some("")), ("error", Some("gone"))] {
            let error = json!({"message":"gone"});
            tell(
                &mut ws,
                json!({"type":kind,"streamId":"attach-1","value":1,"error":error}),
            );
            match (next(), reason) {
                (Signal::Item(stream, value), None) => {
                    assert_eq!((&*stream, value), ("attach-1", json!(1)));
                }
                (Signal::Closed(stream, text), Some(reason)) => {
                    assert_eq!((&*stream, &*text), ("attach-1", reason));
                }
                _ => panic!("{kind}"),
            }
        }
    }
    /// The Harness names the record of this state in another way than a change
    /// of it does, and knows more than is drawn.
    #[test]
    fn the_state_of_plugins_says_what_record_it_belongs_to() {
        let plan = json!({"active":true});
        let state = json!({"asOfSeq":41,"values":{"plan":plan,"title":"a","permissions":{}}});
        for (value, read) in [
            (
                state,
                json!({"asOf":41,"plan":plan,"actionCards":null,"inbox":null,"userQuestions":null}),
            ),
            // A session that is gone.
            (
                Value::Null,
                json!({"asOf":null,"plan":null,"actionCards":null,"inbox":null,"userQuestions":null}),
            ),
        ] {
            let (api, calls) = answering(move |_| Ok(value.clone()));
            let method = "session/projections";
            let args = json!({"request":{"sessionId":"session"}});
            let job = Job::Long("request".into(), method, args.clone(), None);
            let Update::Long(subject, _, Ok(state)) = execute(&api, job) else {
                panic!("there is no state")
            };
            assert_eq!((&*subject, state), ("request", read));
            let sent = ("/api/session/projections".to_owned(), args);
            assert_eq!(Vec::from_iter(calls.try_iter()), [sent]);
        }
    }
    /// A picture of the history can have another size and format than it says.
    #[test]
    fn a_picture_of_the_history_is_checked() {
        use base64::{Engine, engine::general_purpose::STANDARD};
        use image::ImageFormat::{Gif, Jpeg, Png, WebP};

        let file = |format| {
            let mut bytes = std::io::Cursor::new(Vec::new());
            let picture = image::DynamicImage::new_rgb8(3, 2);
            picture.write_to(&mut bytes, format).unwrap();
            STANDARD.encode(bytes.into_inner())
        };
        let load = |(width, height): (u32, u32), media: &str, data: &str| {
            let value = json!({"attachment":{"mediaType":media},"data":data});
            let (api, calls) = answering(move |_| Ok(value.clone()));
            let file = json!({"attachmentId":"id","width":width,"height":height,"more":1});
            let picture = Picture::read(&json!({"attachment":file})).unwrap();
            let job = Job::Picture("session".into(), picture);
            let Update::Picture(id, result) = execute(&api, job) else {
                unreachable!()
            };
            assert_eq!(&*id, "id");
            let args = json!({"request":{"sessionId":"session","attachment":file}});
            let asked = ("/api/session/attachment".to_owned(), args);
            let sent = Vec::from_iter(calls.try_iter());
            assert!(sent.is_empty() || sent == [asked], "{sent:?}");
            (
                result.err().map(|e| e.to_string()).unwrap_or_default(),
                sent.len(),
            )
        };
        let small = (3, 2);
        for (media, format, other) in [
            ("image/png", Png, Jpeg),
            ("image/jpeg", Jpeg, WebP),
            ("image/webp", WebP, Gif),
            ("image/gif", Gif, Png),
        ] {
            assert_eq!(load(small, media, &file(format)), (String::new(), 1));
            assert_ne!(load(small, media, &file(other)).0, "", "{media}");
        }
        let (reason, _) = load(small, "image/svg+xml", &file(Png));
        assert!(reason.contains("不支持的图片格式 image/svg+xml"));
        assert_ne!(load(small, "image/png", "no base64").0, "");
        // Too large to be decoded, so it is not even asked for.
        assert_eq!(load((8000, 6000), "image/png", &file(Png)).1, 1);
        let (reason, asked) = load((8000, 6001), "image/png", &file(Png));
        assert!(reason.contains("图片尺寸过大") && asked == 0, "{reason}");
    }
    /// A reply of any length would fill the memory.
    #[test]
    fn a_picture_is_only_read_up_to_a_limit() {
        let api = serve(|_, _, stream| {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
            let part = vec![b' '; 1 << 20];
            (0..128).all(|_| stream.write_all(&part).is_ok());
        });
        let picture = Picture::read(&json!({"attachment":{"attachmentId":"id"}})).unwrap();
        let Err(e) = api.picture("session", &picture) else {
            panic!("it is no picture")
        };
        assert!(e.is::<PageTooLarge>(), "{e}");
    }
    /// The user picks one name. No other file in its folder may change.
    #[test]
    fn an_export_only_touches_its_own_file() {
        let api = serve(|path, _, stream| {
            let length = if path.contains("cut") { 100 } else { 4 };
            let _ = stream.write_all(format!("{}full", head(length)).as_bytes());
        });
        let folder = Folder::new();
        let other = ("log.zip.part".to_owned(), "of the user".to_owned());
        std::fs::write(folder.0.join(&other.0), &other.1).unwrap();
        let target = folder.0.join("log.zip");
        let place = Place::choose(target.clone()).unwrap();
        assert!(api.export("cut", &place).is_err());
        assert_eq!(folder.files(), std::slice::from_ref(&other));
        api.export("whole", &place).unwrap();
        assert_eq!(folder.files(), [("log.zip".into(), "full".into()), other]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&target).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }
    /// The log can take a while. What it may replace is settled before.
    #[test]
    fn an_export_knows_what_it_was_chosen_to_replace() {
        let folder = Folder::new();
        let target = folder.0.join("log.zip");
        let place = Place::choose(target.clone()).unwrap();
        let api = serve(move |_, _, stream| {
            std::fs::write(&target, "of the user").unwrap();
            let _ = stream.write_all(format!("{}full", head(4)).as_bytes());
        });
        assert!(api.export("a", &place).is_err());
        assert_eq!(folder.files(), [("log.zip".into(), "of the user".into())]);
    }
    /// Two exports to one name do not mix. The first one stays, because
    /// nobody has agreed to lose it.
    #[test]
    fn exports_to_the_same_name_stay_whole() {
        let (go, wait) = mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        let api = serve(move |path, _, stream| {
            let _ = stream.write_all(head(8).as_bytes());
            if path.contains("slow") {
                let _ = stream.write_all(b"AAAA");
                wait.lock().unwrap().recv().unwrap();
                let _ = stream.write_all(b"AAAA");
            } else {
                let _ = stream.write_all(b"BBBBBBBB");
            }
        });
        let folder = Folder::new();
        let place = || Place::choose(folder.0.join("log.zip")).unwrap();
        let (first, second) = (place(), place());
        let slow = thread::spawn({
            let api = api.clone();
            move || api.export("slow", &first)
        });
        let started = std::time::Instant::now();
        while !folder.files().iter().any(|(_, text)| text == "AAAA") {
            if slow.is_finished() {
                panic!("the slow export has ended: {:?}", slow.join().unwrap());
            }
            let waited = started.elapsed();
            assert!(waited < Duration::from_secs(20), "{:?}", folder.files());
            thread::sleep(Duration::from_millis(2));
        }
        api.export("quick", &second).unwrap();
        go.send(()).unwrap();
        assert!(slow.join().unwrap().is_err());
        assert_eq!(folder.files(), [("log.zip".into(), "BBBBBBBB".into())]);
    }
    /// A Harness that takes everything, and what it was asked for.
    fn recorder() -> (Api, mpsc::Receiver<(String, Value)>) {
        answering(|_| Ok(taken()))
    }
    fn taken() -> Value {
        json!({"receiptId":"receipt","accepted":true})
    }
    /// A Harness with an answer or an error for each path. It hangs up instead
    /// of giving an empty reason.
    fn answering(
        answer: impl Fn(&str) -> Result<Value, String> + Send + Sync + 'static,
    ) -> (Api, mpsc::Receiver<(String, Value)>) {
        let (tx, calls) = mpsc::channel();
        let tx = Mutex::new(tx);
        let api = serve(move |path, body, stream| {
            let args = body["payload"]["args"].clone();
            tx.lock().unwrap().send((path.to_owned(), args)).unwrap();
            let result = match answer(path) {
                Ok(value) => json!({"ok":true,"value":value}),
                Err(reason) if reason.is_empty() => return,
                Err(reason) => json!({"ok":false,"error":{"message":reason}}),
            };
            let _ = stream.write_all(reply(&body, result).as_bytes());
        });
        (api, calls)
    }
    /// The two ways that a file can go.
    fn taking(file: PathBuf) -> [Job; 2] {
        let file = Attached::read(file);
        let args = json!({"agentId":"session","line":"/plan"});
        let id = String::from("session");
        [
            Job::Prompt(
                0,
                id.clone(),
                "look".into(),
                Some(file.clone()),
                Uuid::nil(),
            ),
            Job::Long(id, "commands/execute", args, Some(file)),
        ]
    }
    /// The user saw it in the composer. By the time it is sent, its path can
    /// hold something else. The model only sees an image that goes as one.
    #[test]
    fn a_file_is_sent_as_it_was_chosen() {
        use base64::{Engine, engine::general_purpose::STANDARD};

        let (api, calls) = recorder();
        let folder = Folder::new();
        let path = folder.0.join("file");
        let picture = |format, width| {
            let mut bytes = std::io::Cursor::new(Vec::new());
            let picture = image::RgbaImage::new(width, 1);
            picture.write_to(&mut bytes, format).unwrap();
            bytes.into_inner()
        };
        let (png, gif) = (image::ImageFormat::Png, image::ImageFormat::Gif);
        let text = |text: &str| text.as_bytes().to_vec();
        for (media, chosen, later) in [
            (Some("image/png"), picture(png, 1), Some(picture(png, 2))),
            (Some("image/gif"), picture(gif, 1), Some(picture(png, 1))),
            (None, text("one"), Some(text("two"))),
            (None, text("one"), None),
        ] {
            std::fs::write(&path, &chosen).unwrap();
            let jobs = taking(path.clone());
            match later {
                Some(later) => std::fs::write(&path, later).unwrap(),
                None => std::fs::remove_file(&path).unwrap(),
            }
            let data = STANDARD.encode(&chosen);
            let upload = json!({"agentId":"session","request":{"name":"file","data":data}});
            let upload = ("/api/fileUploads/upload".to_owned(), upload);
            let (upload, file) = match media {
                Some(media) => (
                    None,
                    json!({"type":"image","mediaType":media,"name":"file","data":data}),
                ),
                None => (Some(upload), json!({"type":"file","receiptId":"receipt"})),
            };
            let message = json!({"request":{"sessionId":"session","mode":"queue",
                "requestId":Uuid::nil().to_string(),
                "content":[{"type":"text","text":"look"},file]}});
            let command = json!({"agentId":"session","line":"/plan","submittedAttachments":[file]});
            let sent = [
                ("/api/session/prompt", message),
                ("/api/commands/execute", command),
            ];
            for (job, (path, args)) in jobs.into_iter().zip(sent) {
                let (Update::Response(.., result) | Update::Long(.., result)) = execute(&api, job)
                else {
                    unreachable!()
                };
                result.unwrap();
                let mut expected = Vec::from_iter(upload.clone());
                expected.push((path.to_owned(), args));
                assert_eq!(Vec::from_iter(calls.try_iter()), expected);
            }
        }
    }
    #[test]
    fn a_file_can_have_sixteen_mebibytes() {
        use base64::{Engine, engine::general_purpose::STANDARD};

        let folder = Folder::new();
        let path = folder.0.join("large.bin");
        let mut bytes: Vec<u8> = (0..16 << 20).map(|i: u32| (i % 251) as u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let (api, calls) = recorder();
        let [message, _] = taking(path.clone());
        let Update::Response(.., Ok(_)) = execute(&api, message) else {
            panic!("it was not sent")
        };
        let (upload, args) = calls.try_recv().unwrap();
        assert_eq!(upload, "/api/fileUploads/upload");
        let data = STANDARD.decode(s(&args["request"]["data"])).unwrap();
        assert!(data == bytes, "{} of {}", data.len(), bytes.len());
        assert_eq!(calls.try_recv().unwrap().0, "/api/session/prompt");
        // With one more, neither the file nor its message is sent.
        bytes.push(0);
        std::fs::write(&path, &bytes).unwrap();
        for job in taking(path.clone()) {
            let (Update::Response(.., result) | Update::Long(.., result)) = execute(&api, job)
            else {
                unreachable!()
            };
            let reason = result.unwrap_err().to_string();
            assert!(reason.contains("16 MiB"), "{reason}");
        }
        assert!(calls.try_recv().is_err());
    }
    /// What belongs to a file is not sent without it.
    #[test]
    fn nothing_is_sent_when_its_file_could_not_be_read() {
        let (api, calls) = recorder();
        let folder = Folder::new();
        let path = folder.0.join("late");
        let jobs = taking(path.clone());
        std::fs::write(&path, "text").unwrap();
        for job in jobs {
            let (Update::Response(.., result) | Update::Long(.., result)) = execute(&api, job)
            else {
                unreachable!()
            };
            let reason = result.unwrap_err().to_string();
            assert!(reason.contains("请重新选择") && reason.contains("附件不存在"));
        }
        assert!(calls.try_recv().is_err());
    }
    /// Nor when the Harness did not take it. Then a second try is no repetition.
    #[test]
    fn nothing_is_sent_when_its_file_was_not_taken() {
        let folder = Folder::new();
        let path = folder.0.join("notes.txt");
        std::fs::write(&path, "text").unwrap();
        let full = || Err("no space".to_owned());
        for (answer, reason) in [
            (full(), "no space"),
            (Err(String::new()), ""),
            (Ok(json!({})), "凭据"),
            (Ok(json!({"receiptId":1})), "凭据"),
        ] {
            let (api, calls) = answering(move |path| match path {
                "/api/fileUploads/upload" => answer.clone(),
                _ => Ok(taken()),
            });
            for job in taking(path.clone()) {
                let (Update::Response(.., result) | Update::Long(.., result)) = execute(&api, job)
                else {
                    unreachable!()
                };
                let e = result.unwrap_err();
                let text = e.to_string();
                assert!(
                    e.is::<NotSent>() && text.contains("未发送") && text.contains(reason),
                    "{text}"
                );
                let sent = calls.try_iter().map(|(path, _)| path);
                assert_eq!(Vec::from_iter(sent), ["/api/fileUploads/upload"]);
            }
        }
    }
    /// An upload can take a while, and the Harness goes by the name in a line.
    /// Another plugin can have it by then.
    #[test]
    fn a_name_is_looked_up_again_after_an_upload() {
        let command = |id: &str| json!([{"name":"note","definitionId":id,"input":{}}]);
        let skill = |path: &str| json!({"skills":[{"name":"note","path":path}]});
        let own = |id: &str| What::Command(id.into(), true);
        let (none, no_skills) = (json!([]), json!({"skills":[]}));
        let timeout = || Err("timeout".to_owned());
        let absent = || Err("skill registry is absent: neither this session's …".to_owned());
        let cases = [
            (own("a"), Ok(command("a")), timeout(), ""),
            (
                own("a"),
                Ok(command("b")),
                timeout(),
                "不再是写下时的那条指令",
            ),
            (
                own("a"),
                Ok(none.clone()),
                timeout(),
                "当前会话没有这条指令",
            ),
            (own("a"), timeout(), timeout(), "timeout"),
            (What::Text, Ok(none.clone()), Ok(no_skills.clone()), ""),
            (What::Text, Ok(none.clone()), absent(), ""),
            (
                What::Text,
                Ok(command("a")),
                Ok(no_skills.clone()),
                "现在有同名的指令",
            ),
            (
                What::Text,
                Ok(none.clone()),
                Ok(skill("a")),
                "现在有同名的技能",
            ),
            (What::Text, Ok(none.clone()), timeout(), "timeout"),
            (
                What::Skill("a".into()),
                Ok(none.clone()),
                Ok(skill("a")),
                "",
            ),
            (
                What::Skill("a".into()),
                Ok(none.clone()),
                Ok(skill("b")),
                "不再是写下时的那个技能",
            ),
            (
                What::Skill("a".into()),
                Ok(none),
                absent(),
                "不再是写下时的那个技能",
            ),
        ];
        let folder = Folder::new();
        let text = folder.0.join("notes.txt");
        std::fs::write(&text, "text").unwrap();
        let picture = folder.0.join("picture");
        image::RgbaImage::new(1, 1)
            .save_with_format(&picture, image::ImageFormat::Png)
            .unwrap();
        for (own, commands, skills, problem) in cases {
            let case = format!("{own:?} {commands:?} {skills:?}");
            let runs = matches!(own, What::Command(..));
            let (api, calls) = answering(move |path| match path {
                "/api/commands/list" => commands.clone(),
                "/api/skills/list" => skills.clone(),
                _ => Ok(taken()),
            });
            let send = |path: &PathBuf| {
                let mut file = Attached::read(path.clone());
                file.line = Some(Line::new("/note look".into(), own.clone()));
                let id = String::from("session");
                let args = json!({"agentId":"session","line":"/note look"});
                let job = match runs {
                    true => Job::Long(id, "commands/execute", args, Some(file)),
                    false => Job::Prompt(0, id, "/note look".into(), Some(file), Uuid::nil()),
                };
                let (Update::Response(.., result) | Update::Long(.., result)) = execute(&api, job)
                else {
                    unreachable!()
                };
                (result, Vec::from_iter(calls.try_iter()))
            };
            let (result, sent) = send(&text);
            let last = match runs {
                true => "/api/commands/execute",
                false => "/api/session/prompt",
            };
            let mut expected = vec!["/api/fileUploads/upload", "/api/commands/list"];
            // A command comes before a skill, so these do not matter then.
            expected.extend((!runs).then_some("/api/skills/list"));
            expected.extend(problem.is_empty().then_some(last));
            let paths = sent.iter().map(|(path, _)| path.as_str());
            assert_eq!(Vec::from_iter(paths), expected, "{case}");
            assert_eq!(sent[1].1, json!({"agentId":"session"}));
            if let Some((_, args)) = sent.iter().find(|(path, _)| path == "/api/skills/list") {
                assert_eq!(*args, json!({"request":{"sessionId":"session"}}));
            }
            match result {
                Ok(_) => assert_eq!(problem, "", "{case}"),
                Err(e) => {
                    assert!(e.is::<NotSent>(), "{case}: {e}");
                    let told = !problem.is_empty() && e.to_string().contains(problem);
                    assert!(told && e.to_string().contains("未发送"), "{case}: {e}");
                }
            }
            // An image goes with the line itself.
            let (result, sent) = send(&picture);
            result.unwrap();
            let paths = sent.iter().map(|(path, _)| path.as_str());
            assert_eq!(Vec::from_iter(paths), [last], "{case}");
        }
    }
    /// A reply names its request, and the file belongs to its session.
    #[test]
    fn the_file_of_a_command_goes_to_its_session() {
        let (api, calls) = recorder();
        let folder = Folder::new();
        let path = folder.0.join("notes.txt");
        std::fs::write(&path, "text").unwrap();
        let args = json!({"agentId":"session","line":"/plan","submittedAttachments":[]});
        let file = Some(Attached::read(path));
        let job = Job::Long("request".into(), "commands/execute", args, file);
        let Update::Long(subject, _, result) = execute(&api, job) else {
            unreachable!()
        };
        result.unwrap();
        assert_eq!(subject, "request");
        let upload = calls.try_recv().unwrap();
        assert_eq!(upload.0, "/api/fileUploads/upload");
        assert_eq!(upload.1["agentId"], "session");
        let sent = calls.try_recv().unwrap().1;
        assert_eq!(sent["submittedAttachments"][0]["receiptId"], "receipt");
    }
    #[test]
    fn only_loopback() {
        for raw in [
            "http://example.com/?token=x",
            "http://127.0.0.1@example.com/?token=x",
            "http://localhost/",
            "http://localhost/?token=",
        ] {
            assert!(endpoint(raw).is_err())
        }
        assert_eq!(
            endpoint("http://127.0.0.1:3333/?token=a").unwrap().0,
            "http://127.0.0.1:3333"
        );
    }
}

#[cfg(test)]
#[path = "live_test.rs"]
mod live_test;
