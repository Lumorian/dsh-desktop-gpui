"""Run with python3 tests/integration.py after staging the runtime. No real model needed."""
import http.server
import json
import os
from pathlib import Path
import select
import shlex
import subprocess
import tempfile
import threading


class Model(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"]))
        # Keep the first turn open until the host cancels it. Its history can
        # still appear in the request that processes the next queued prompt.
        if b"hold-for-cancel" in body and b"resume-after-stop" not in body:
            select.select([self.connection], [], [], 20)
            return
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for delta in [{"role": "assistant"}, {"content": "pong"}, {"content": " 中文"}, {}]:
            item = dict(id="test", object="chat.completion.chunk", created=1, model="echo",
                        choices=[dict(index=0, delta=delta, finish_reason=None if delta else "stop")])
            self.wfile.write(("data: " + json.dumps(item) + "\n\n").encode())
        self.wfile.write(b"data: [DONE]\n\n")


with tempfile.TemporaryDirectory() as home, http.server.ThreadingHTTPServer(("127.0.0.1", 0), Model) as mock:
    threading.Thread(target=mock.serve_forever, daemon=True).start()
    env = dict(os.environ, DSH_HOME=home, DSH_PROFILE="web", MOCK_DSH_KEY="test")
    for name in ["DSH_BIN", "NODE_PATH", "NODE_OPTIONS", "DSH_WEB_URL", "DEEPSEEK_API_KEY", "OPENAI_API_KEY", "ANTHROPIC_API_KEY"]:
        env.pop(name, None)
    runtime = Path(env.get("DSH_RUNTIME", "target/release/runtime")).resolve()
    env.update(DSH_RUNTIME=str(runtime), DSH_TEST_EMPTY_PATH="1", CARGO_BUILD_JOBS="1")
    node = runtime / "bin" / ("node.exe" if os.name == "nt" else "node")
    dsh = runtime / "node_modules/@deepseek-ai/dsh/lib/bin.js"
    subprocess.run([node, dsh, "web", "--help"], env=dict(env, PATH=str(runtime / "bin")),
                   check=True, stdout=subprocess.DEVNULL)
    # Local service-only plugin, installed under the test profile, not the runtime.
    profile_dir = Path(home) / "profiles/web"
    probe = profile_dir / "node_modules/dsh-desktop-test-probe"
    probe.mkdir(parents=True)
    (probe / "package.json").write_text(json.dumps(dict(
        name=probe.name, version="1.0.0", main="index.js", type="module")))
    (probe / "index.js").write_text(
        "import {appendFileSync} from 'node:fs'; export function apply() {"
        "appendFileSync(process.env.DSH_TEST_MARKER, 'loaded\\n'); }")
    env["DSH_TEST_MARKER"] = str(Path(home) / "probe-loaded")
    (profile_dir / "cordis.patch.yml").write_text(f"""- id: llm-pi-ai
  config:
    providers:
      local-test:
        apiKeyEnv: MOCK_DSH_KEY
        api: openai-completions
        baseURL: http://127.0.0.1:{mock.server_port}/v1
        models:
          - id: echo
- insert:
    - id: desktop-test-probe
      name: dsh-desktop-test-probe
""")
    profile = ["--release"] if env.get("DSH_TEST_RELEASE") else []
    flags = shlex.split(env.get("DSH_CARGO_FLAGS", ""))
    subprocess.run(["cargo", "test", *profile, "--locked", "--offline", *flags, "live_harness", "--", "--ignored", "--nocapture"],
                   env=env, check=True, timeout=150)
