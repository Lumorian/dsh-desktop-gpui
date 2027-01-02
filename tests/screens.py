"""Use the real window without a display: python3 tests/screens.py [test ...]

Starts the staged Harness in an empty home with a scripted model, prepares
sessions, and runs the ignored tests of src/screens.rs. They click and type in
the window and check what the Harness received. Works on macOS and Linux, needs
no API key, and leaves screenshots in target/screens.
"""
import http.client
import http.server
import json
import os
from pathlib import Path
import re
import shlex
import socket
import socketserver
import struct
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import parse_qs, urlsplit
import uuid
import zlib

ROOT = Path(__file__).resolve().parent.parent
MARKDOWN = '''先看结论：**长会话滚动**不再抖动，`flush_tail` 每批只重排一段后缀。

## 改动概览

1. 合并增量，*每 16 ms* 刷新一次
2. 列表只从首个变动块重新测量
   - 前插历史时保持视口
   - ~~整表重排~~ 已移除
3. 参考 [GPUI 文档](https://www.gpui.rs)

> 可见文本按内容校验缓存，不依赖行号。

| 场景 | P95 | 结果 |
| --- | ---: | :---: |
| 滚动 | 9.7 ms | 通过 |
| 流式 | 7.2 ms | 通过 |

```rust
/// Each stream batch invalidates just one suffix.
fn flush_tail(&mut self) {
    if let Some(start) = self.dirty_tail.take() {
        let end = self.list.item_count(); // measured rows
        self.list.splice(start..end, self.rows.len() - start);
    }
}
```

```diff
-    cx.notify();
+    if changed { cx.notify(); }
```

- [x] 单元测试
- [ ] Windows 实机验证

行内公式 $e^{i\\pi}+1=0$，完。'''


# What the user writes, which also tells the scripted model what to do.
PROMPTS = {
    "tools": "修复滚动并补充测试。",
    "markdown": "总结这次改动。",
    "image": "看看 chart.png 里是什么。",
    "ask": "验证前先问清楚范围。",
    "escalate": "在工作区外写一个测试文件。",
    "plan": "为终端面板制定计划。",
    "plugin": "怎样跟踪长程任务的进展？",
    "page": "想要一个团队日历页面。",
}


def offer(**card):
    return "可以这样做：\n\n```action-card\n" + json.dumps(card, ensure_ascii=False) + "\n```\n"


def call(name, key, **args):
    return dict(id=key, type="function", function=dict(name=name, arguments=json.dumps(args, ensure_ascii=False)))


def scenes(folder):
    """Tool calls for each step of a scene, and the reply after them."""
    question = [
        dict(id="target", header="目标平台", question="先在哪个平台验证？", options=[
            dict(label="Linux x64 (Recommended)", description="已有完整测试环境"),
            dict(label="macOS", description="需要实机"), dict(label="Windows")]),
        dict(id="scope", header="范围", question="需要覆盖哪些功能？", multi_select=True, options=[
            dict(label="终端"), dict(label="时间线", description="含子调用"), dict(label="图片")]),
        dict(id="note", question="还有补充说明吗？")]
    plan = "# 终端面板\n\n先接入连接协议，再做渲染。\n\n1. 连接 `terminal/attach`\n2. 渲染屏幕\n\n```rust\nfn attach() {}\n```\n"
    return {
        "tools": ([
            [call("bash", "c1", command="ls && printf '\\033[32mok\\033[0m \\033[1;31mwarn\\033[0m\\n'", description="列出工作区文件")],
            [call("read", "c2", file_path=f"{folder}/main.rs"), call("read", "c3", file_path=f"{folder}/util.py")],
            [call("edit", "c4", file_path=f"{folder}/main.rs", old_string='println!("hello");',
                  new_string='let name = "GPUI";\n    println!("hello {name}");')],
            [call("write", "c5", file_path=f"{folder}/notes.md", content="# 记录\n\n- 已更新 main.rs\n")],
            [call("grep", "c6", pattern="println", path=folder), call("glob", "c7", pattern="**/*.py", path=folder)],
            [call("bash", "c8", command="echo boom >&2; exit 3", description="失败示例")],
        ], "已完成：改了 `main.rs`，新增 `notes.md`。最后一条命令退出码为 3，属预期。"),
        "markdown": ([], MARKDOWN),
        "image": ([[call("read_image", "i1", file_path=f"{folder}/chart.png")]], "图里是一张柱状图。"),
        "ask": ([[call("ask_user_question", "q1", questions=question)]], "收到，按你的选择继续。"),
        "escalate": ([[call("bash", "e1", command=f"touch {folder}-outside && echo done", description="在工作区外创建文件",
                            sandbox_permissions="danger-full-access", justification="需要在工作区以外写入一个测试文件")]], "已处理。"),
        "plan": ([[call("exit_plan_mode", "p1", plan=plan)]], "开始执行计划。"),
        "plugin": ([], offer(action="enable_official_plugin", title="时间线", brief="在长程任务中跟踪进展。",
                             details=dict(name="@deepseek-ai/dsh-timeline"))),
        "page": ([], offer(action="create_personalized_page", title="团队日历", brief="按月显示会议，可以翻页。",
                           details=dict(slot="page", initialContent="12 日 评审\n18 日 发布"))),
    }


def words(message):
    content = message.get("content") or ""
    return content if isinstance(content, str) else " ".join(part.get("text", "") for part in content)


class Model(http.server.BaseHTTPRequestHandler):
    """An OpenAI-compatible model that plays the scene of a known prompt."""
    scenes = {}

    def log_message(self, *args):
        pass

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        messages, steps, reply = body["messages"], [], ""
        users = [i for i, m in enumerate(messages) if m["role"] == "user"]
        for at in reversed(users):
            name = next((name for name, prompt in PROMPTS.items() if prompt in words(messages[at])), None)
            if name in self.scenes:
                steps, reply = self.scenes[name]
                done = sum(m["role"] == "assistant" and bool(m.get("tool_calls")) for m in messages[at:])
                steps = steps[done:]
                break
            # Answered with what arrived.
            if words(messages[at]).startswith("回显"):
                images = sum(part.get("type") == "image_url" for part in messages[at]["content"] if isinstance(part, dict))
                reply = f"收到 {images} 张图片"
                break
        deltas = [{"role": "assistant"}]
        if steps and body.get("tools"):
            deltas += [{"reasoning_content": "先确认现状。"}]
            deltas += [{"tool_calls": [dict(item, index=i)]} for i, item in enumerate(steps[0])]
            finish = "tool_calls"
        else:
            deltas += [{"content": reply[i:i + 24]} for i in range(0, len(reply), 24)] or [{"content": "好的"}]
            finish = "stop"
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for delta in deltas + [{}]:
            item = dict(id="t", object="chat.completion.chunk", created=1, model="echo",
                        choices=[dict(index=0, delta=delta, finish_reason=None if delta else finish)])
            if not delta:
                item["usage"] = dict(prompt_tokens=1834, completion_tokens=212, total_tokens=2046)
            self.wfile.write(("data: " + json.dumps(item) + "\n\n").encode())
        self.wfile.write(b"data: [DONE]\n\n")


class Server(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True


class Api:
    def __init__(self, url):
        parts = urlsplit(url)
        self.address = parts.hostname, parts.port
        self.origin = f"http://{parts.hostname}:{parts.port}"
        link = http.client.HTTPConnection(*self.address)
        token = parse_qs(parts.query)["token"][0]
        link.request("GET", f"/connect?token={token}&interactions=none", headers={"Origin": self.origin})
        self.cookie = link.getresponse().getheader("set-cookie").split(";")[0]

    def __call__(self, method, seconds=60, **args):
        link = http.client.HTTPConnection(*self.address, timeout=seconds)
        body = dict(type="client-request", rpcId=str(uuid.uuid4()), method=method, payload=dict(args=args))
        link.request("POST", "/api/" + method, json.dumps(body),
                     {"Content-Type": "application/json", "Cookie": self.cookie, "Origin": self.origin})
        result = json.loads(link.getresponse().read())["result"]
        if not result["ok"]:
            raise RuntimeError(f"{method}: {result['error']}")
        return result.get("value")


def png(width, height):
    """A bar chart."""
    rows = b""
    for y in range(height):
        rows += b"\0"
        for x in range(width):
            bar = x % 60 > 12 and y > (150, 90, 120, 40, 70, 20)[x // 60]
            rows += bytes((72, 127, 255) if bar else (246, 248, 252))
    chunk = lambda kind, data: struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
    head = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", head) + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b"")


def plugin(folder):
    """A package with one command and a page of documentation."""
    files = {
        "package.json": json.dumps({
            "name": "dsh-plugin-demo", "version": "1.2.3", "type": "module", "description": "演示插件：提供一条指令",
            "dsh": {"bundle": {"patch": "./cordis.patch.yml"}},
            "exports": {".": "./index.js", "./cordis.patch.yml": "./cordis.patch.yml", "./package.json": "./package.json"}}),
        "cordis.patch.yml": "- insert:\n    - id: demo-greeting\n      name: dsh-plugin-demo\n",
        "README.md": "# 演示插件\n\n提供 `/greet` 指令。\n\n```js\nexport const name = \"demo\"\n```\n",
        "index.js": """export const name = 'demo-greeting'
export const inject = ['commands']
export function apply(ctx) {
  ctx.commands.register({
    name: 'greet', description: '由演示插件提供的问候', input: { hint: '<名字>' },
    handler: ({ rawInput }) => ({ kind: 'success', text: `你好，${rawInput.trim() || '世界'}` }),
  })
}
""",
    }
    folder.mkdir()
    for name, text in files.items():
        (folder / name).write_text(text, encoding="utf-8")


def wait_until_active(api, title, request, limit=60):
    """Stop the script when a session still cannot be used after this time."""
    end, state = time.monotonic() + limit, None
    while (left := end - time.monotonic()) > 0:
        try:
            state = api("session/state", seconds=left, request=request)
        except socket.timeout:
            break
        if state["active"]:
            return
        time.sleep(.05)
    raise SystemExit(f"{title}: not active after {limit} s, last state {json.dumps(state, ensure_ascii=False)}")


def seed(api, folder):
    """One session per scene. A question or an approval stays open."""
    workspace = api("workspace/create", request=dict(path=str(folder)))["workspace"]["workspaceId"]
    for title, scene in [("看图", "image"), ("创建页面", "page"), ("推荐插件", "plugin"), ("制定计划", "plan"),
                         ("越权命令", "escalate"), ("回答问题", "ask"), ("Markdown 与代码高亮", "markdown"),
                         ("修复滚动并补充测试", "tools")]:
        session = api("session/create", request=dict(workspaceId=workspace))["sessionId"]
        request = dict(sessionId=session)
        api("session/selectModel", request=dict(request, provider="local-test", model="echo"))
        wait_until_active(api, title, request)
        api("permissionPresets/set", request=dict(request, preset="workspace-write"))
        if scene == "plan":
            api("commands/execute", agentId=session, line="/plan", submittedAttachments=[])
        content = [dict(type="text", text=PROMPTS[scene])]
        api("session/prompt", request=dict(request, mode="queue", requestId=str(uuid.uuid4()), content=content))
        if scene not in ("ask", "escalate", "plan"):
            api("session/wait", request=dict(request, maxMessages=1, timeoutMs=30000))
        api("session/rename", request=dict(request, title=title))


def main():
    runtime = Path(os.environ.get("DSH_RUNTIME", ROOT / "target/release/runtime")).resolve()
    keep = {k: v for k, v in os.environ.items() if not re.search("API_KEY|^DSH_|^NODE_", k)}
    # A short path without a user name, because screenshots show it.
    with tempfile.TemporaryDirectory(prefix="dsh-", dir="/tmp") as temp, Server(("127.0.0.1", 0), Model) as model:
        temp = Path(temp).resolve()
        home, folder = temp / "home", temp / "demo"
        home.mkdir()
        folder.mkdir()
        plugin(temp / "plugin")
        (folder / "main.rs").write_text('use std::collections::HashMap;\n\nfn main() {\n    println!("hello");\n'
                                        '    let mut seen: HashMap<&str, usize> = HashMap::new();\n    seen.insert("a", 1);\n}\n')
        (folder / "util.py").write_text('import json\n\n\ndef load(path):\n    """Read JSON."""\n    with open(path) as f:\n'
                                        '        return json.load(f)\n')
        (folder / "chart.png").write_bytes(png(360, 220))
        Model.scenes = scenes(str(folder))
        threading.Thread(target=model.serve_forever, daemon=True).start()
        node = [runtime / "bin/node", runtime / "node_modules/@deepseek-ai/dsh/lib/bin.js"]
        # The system profile puts the names of the computer and the user into the prompt.
        for name in (".bash_profile", ".bashrc"):
            (home / name).write_text("PS1='demo $ '\n")
        env = dict(keep, DSH_HOME=str(home), HOME=str(home), MOCK_DSH_KEY="test", SHELL="/bin/bash",
                   BASH_SILENCE_DEPRECATION_WARNING="1",
                   PATH=os.pathsep.join([str(runtime / "bin"), str(runtime / "node_modules/.bin"), "/usr/bin:/bin:/usr/sbin:/sbin"]))
        subprocess.run([*node, "web", "--help"], env=env, cwd=home, check=True, stdout=subprocess.DEVNULL)
        (home / "profiles/web/cordis.patch.yml").write_text(f"""- id: llm-pi-ai
  config:
    providers:
      local-test:
        apiKeyEnv: MOCK_DSH_KEY
        api: openai-completions
        baseURL: http://127.0.0.1:{model.server_port}/v1
        models:
          - id: echo
            input: [text, image]
            reasoning: true
# A terminal takes this much input at once, and has at most this many rows.
# The defaults are far higher.
- id: typert-gateway
  config:
    streamInboxBytes: 4096
- id: terminal-controller
  config:
    maxInputBytes: 1000
    maxRows: 20
""")
        log = open(temp / "harness.log", "w+")
        host = subprocess.Popen([*node, "--profile", "web", "--host", "127.0.0.1", "--port", "0", "--no-open"],
                                env=env, cwd=home, stdout=log, stderr=subprocess.STDOUT, text=True)
        try:
            url = None
            for _ in range(600):
                url = re.search(r"http://127\.0\.0\.1:\d+/\?token=\S+", (temp / "harness.log").read_text())
                if url or host.poll() is not None:
                    break
                time.sleep(.1)
            if not url:
                raise SystemExit((temp / "harness.log").read_text())
            seed(Api(url[0]), folder)
            shots = ROOT / "target/screens"
            env = dict(os.environ, DSH_WEB_URL=url[0], DSH_SCREENS=str(shots), DSH_TEST_FOLDER=str(temp))
            env.pop("DSH_SESSION", None)
            # The tests change shared settings, so they run one after another.
            flags = shlex.split(os.environ.get("DSH_CARGO_FLAGS", ""))
            command = ["cargo", "test", "--locked", *flags, "--", "--ignored", "--nocapture", "--test-threads=1"]
            for name in sys.argv[1:] or ["screens::"]:
                subprocess.run([*command, name], cwd=ROOT, env=env, check=True, timeout=600)
            print(f"screenshots: {shots}")
        finally:
            host.terminate()
            host.wait(20)


if __name__ == "__main__":
    main()
