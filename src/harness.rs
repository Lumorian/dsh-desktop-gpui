//! The local Harness is the only writer. Use its authenticated Typert gateway,
//! never open session databases or duplicate the profile in the client.
use crate::instance;
use crate::timeline::{PAGE, Page, Row, Timeline, event_rows, s};
use anyhow::{Context, Result, bail, ensure};
use async_channel::Sender;
use reqwest::{blocking::Client, redirect::Policy};
use serde_json::{Value, json};
use std::{
    env,
    io::{BufRead, BufReader, Read},
    net::{Shutdown, TcpStream},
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
    use std::path::{Path, PathBuf};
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
struct Api {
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
    fn connect(raw: &str) -> Result<Self> {
        let client = reqwest::blocking::ClientBuilder::from(Self::http())
            .timeout(Self::HTTP_TIMEOUT)
            .build()?;
        Self::login(raw, "answer", &Cancel::default(), client)
    }
    fn passive(&self, raw: &str, cancel: &Cancel) -> Result<Self> {
        // Each peer gets its own cookie and mux, without spawning another
        // blocking RPC client thread for every keystroke or index retry.
        Self::login(raw, "none", cancel, self.client.clone())
    }
    fn login(raw: &str, interactions: &str, cancel: &Cancel, client: Client) -> Result<Self> {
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
    fn rpc(&self, method: &str, args: Value) -> Result<Value> {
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
            .json(&envelope)
            .send()?
            .error_for_status()?;
        let mut response: Value = if let Some(limit) = limit {
            let mut body = Vec::new();
            r.take(limit as u64 + 1).read_to_end(&mut body)?;
            if body.len() > limit {
                return Err(PageTooLarge.into());
            }
            serde_json::from_slice(&body)?
        } else {
            r.json()?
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
        file: Option<std::path::PathBuf>,
        request_id: Uuid,
    ) -> Result<Value> {
        use base64::{Engine, engine::general_purpose::STANDARD};

        let mut content = Vec::new();
        if !text.trim().is_empty() {
            content.push(json!({"type":"text","text":text}));
        }
        if let Some(path) = file {
            const LIMIT: u64 = 16 * 1024 * 1024;
            ensure!(path.is_file(), "附件不存在或不是普通文件");
            let file = std::fs::File::open(&path)?;
            let mut bytes = Vec::new();
            file.take(LIMIT + 1).read_to_end(&mut bytes)?;
            ensure!(bytes.len() as u64 <= LIMIT, "原生附件上传上限为 16 MiB");
            let name = path
                .file_name()
                .context("附件缺少文件名")?
                .to_string_lossy();
            let upload = self.rpc(
                "fileUploads/upload",
                json!({"agentId":id,"request":{"name":name,"data":STANDARD.encode(bytes)}}),
            )?;
            let receipt = upload["receiptId"]
                .as_str()
                .context("Harness 未返回附件凭据")?;
            content.push(json!({"type":"file","receiptId":receipt}));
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
    fn mux(
        &self,
        limit: usize,
        cancel: &mut Cancel,
    ) -> Result<Option<tungstenite::WebSocket<TcpStream>>> {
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
    fn listen(
        &self,
        epoch: u64,
        id: &str,
        budget: usize,
        cancel: &mut Cancel,
        tx: &Sender<Update>,
    ) -> Result<()> {
        let Some(mut ws) = self.mux(byte_limit(budget), cancel)? else {
            return Ok(());
        };
        ws.get_mut().set_read_timeout(None)?;
        if epoch == 0 {
            ws.send(open("events", "$events", json!({})))?;
            ws.send(open("workspaces", "workspace/follow", json!({})))?;
        } else {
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
            let mut packet: Value = serde_json::from_str(msg.to_text()?)?;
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
                "events" => Update::Interaction(v),
                stream if epoch == 0 && stream == workspace_stream => Update::Workspace(v),
                "state" => Update::State(epoch, v),
                "follow" => match s(&v["type"]) {
                    "snapshot" => Update::Snapshot(epoch, Timeline::snapshot(&v), {
                        let p = &mut v["projections"]["values"];
                        json!({"model":p["modelSelection"]["next"],"permission":p["permissions"]["currentValue"],"mode":p["agentPreset"]})
                    }),
                    "assistant-stream" => Update::Delta(epoch, v["frame"].take()),
                    "event" => {
                        let e = &v["event"];
                        let mut rows = Vec::new();
                        event_rows(e, &mut rows);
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
                            rows,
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
fn open(stream: &str, method: &str, args: Value) -> Message {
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
        let mut packet: Value = serde_json::from_str(msg.to_text()?)?;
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

pub fn address(id: &str) -> Value {
    json!({"kind":"session","sessionId":id})
}

// Cancelling shuts down the blocking socket, including one still in a handshake.
#[derive(Default, Clone)]
struct Cancel {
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
    fn stop(&self) {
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
    Event(u64, u64, String, Vec<Row>, Value),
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
    Prompt(u64, String, String, Option<std::path::PathBuf>, Uuid),
}
// Discard server-only metadata before handing responses to the UI.
// Only expose top-level enable switches, never credentials or schemas.
fn project_response(method: &str, data: &mut Value) {
    match method {
        "settings/describe" => {
            let writable = data["writable"] == true;
            for x in data["namespaces"].as_array_mut().into_iter().flatten() {
                *x = json!({
                   "ns":x["ns"],"enabled":x["value"]["enabled"].as_bool(),
                    "writable":writable && x["revision"].is_u64(),
                    "applies":x["applies"],"revision":x["revision"]
                });
            }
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
#[path = "plugins.rs"]
mod plugins;
#[path = "worker.rs"]
mod worker;
pub use worker::{setting, start};

fn execute(api: &Api, job: Job, tx: &Sender<Update>) -> Update {
    match job {
        Job::Follow(..) | Job::Search(..) | Job::CheckWorkspace(..) => {
            unreachable!("streams are handled by the dispatcher")
        }
        Job::Directories(write) => Update::Response(
            "workspace/updateEnvironment",
            0,
            worker::directory_request(write, tx)
                .and_then(|args| api.rpc("workspace/updateEnvironment", args)),
        ),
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
    #[test]
    fn project_only_enabled_state_for_the_settings_ui() {
        let mut data = json!({"writable":true,"namespaces":[{
            "ns":"provider","revision":7,"applies":"live","schema":{"secret":"omitted"},
            "user":{"key":"omitted"},"value":{"enabled":true,"key":"omitted"}
        }]});
        project_response("settings/describe", &mut data);
        assert_eq!(
            data["namespaces"][0],
            json!({
                "ns":"provider","enabled":true,"writable":true,"revision":7,"applies":"live"
            })
        );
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
