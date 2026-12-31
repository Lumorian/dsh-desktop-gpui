"""Linux only: interrupt the private bundled Host and verify a draft survives."""
import argparse
import http.server
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import tempfile
import threading
from time import monotonic, sleep

from Xlib import X, XK, protocol
from Xlib.ext import xtest
from compare import APP, Server, list_drain, screen, window, screenshot


class Model(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        self.server.received.append(json.dumps(request['messages']))
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()
        for delta in [{'role':'assistant'}, {'content':'recovered'}, {}]:
            packet = dict(id='reply', object='chat.completion.chunk', model='echo', created=1,
                          choices=[dict(index=0, delta=delta, finish_reason=None if delta else 'stop')])
            self.wfile.write(('data: ' + json.dumps(packet) + '\n\n').encode())
        self.wfile.write(b'data: [DONE]\n\n')


def wait_for(check, timeout=15):
    deadline = monotonic() + timeout
    while monotonic() < deadline:
        result = check()
        if result:
            return result
        sleep(.1)
    raise RuntimeError('Timed out waiting for ' + check.__name__)


def seed(home, env, runtime, port):
    cli = [runtime/'bin/node', runtime/'node_modules/@deepseek-ai/dsh/lib/bin.js', 'web']
    subprocess.run([*cli, '--help'], cwd=home, env=env, stdout=subprocess.DEVNULL, check=True)
    (home/'profiles/web/cordis.patch.yml').write_text(f"""- id: llm-pi-ai
  config:
    providers:
      local-test:
        apiKeyEnv: MOCK_DSH_KEY
        api: openai-completions
        baseURL: http://127.0.0.1:{port}/v1
        models:
          - id: echo
""")
    with subprocess.Popen([*cli, '--host', '127.0.0.1', '--port', '0', '--no-open'],
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
                          cwd=home, env=env) as host:
        try:
            for line in host.stdout:
                url = re.search(r'http://127\.0\.0\.1:\d+/\?token=\S+', line)
                if url:
                    threading.Thread(target=list_drain, args=(host.stdout,), daemon=True).start()
                    api = Server(url.group())
                    sid = api.call('session/create', request=dict(cwd=str(home)))['sessionId']
                    api.call('session/selectModel', request=dict(sessionId=sid, provider='local-test', model='echo'))
                    api.call('session/rename', request=dict(sessionId=sid, title='Recovery'))
                    api.http.close()
                    return sid
            raise RuntimeError('No seed Host')
        finally:
            host.terminate()
            host.wait(timeout=10)


def run(app, home, model, output):
    runtime = app.parent/'runtime'
    env = dict(os.environ, HOME=str(home), DSH_HOME=str(home), DSH_PROFILE='web',
               MOCK_DSH_KEY='test', PATH=str(home/'empty'))
    for name in ('DSH_BIN','DSH_RUNTIME','DSH_WEB_URL','DSH_SESSION','NODE_OPTIONS','NODE_PATH',
                 'DEEPSEEK_API_KEY','OPENAI_API_KEY','ANTHROPIC_API_KEY'):
        env.pop(name, None)
    env['DSH_SESSION'] = seed(home, env, runtime, model.server_port)
    with screen(home, env) as display, subprocess.Popen([app], env=env, cwd=home) as proc:
        def child():
            assert proc.poll() is None
            for p in Path(f'/proc/{proc.pid}/task').glob('*/children'):
                try:
                    for pid in p.read_text().split():
                        if Path(f'/proc/{pid}/exe').resolve() == runtime/'bin/node':
                            return int(pid)
                except FileNotFoundError:
                    continue

        def key(name):
            code = display.keysym_to_keycode(XK.string_to_keysym(name))
            for event in (X.KeyPress, X.KeyRelease):
                xtest.fake_input(display, event, code)
            display.sync()
            sleep(.06)

        try:
            w = window(display)
            w.configure(x=0, y=0, width=920, height=800)
            display.sync()
            old = wait_for(child)
            sleep(4)
            w.warp_pointer(560, 710)
            for event in (X.ButtonPress, X.ButtonRelease):
                xtest.fake_input(display, event, 1)
            display.sync()
            sleep(.3)
            for letter in 'draft':
                key(letter)
            sleep(.3)
            screenshot(w, output/'before.png')
            # Same profile must activate this window without creating a second Host.
            subprocess.run([app], env=env, cwd=home, timeout=10, check=True)
            assert child() == old
            assert window(display).id == w.id
            print('Second invocation reused the existing desktop and Host')
            # Signal only this test's own direct child, through a pinned pidfd.
            fd = os.pidfd_open(old)
            try:
                assert child() == old
                signal.pidfd_send_signal(fd, signal.SIGTERM)
            finally:
                os.close(fd)
            wait_for(lambda: (pid := child()) and pid != old)
            sleep(4)
            screenshot(w, output/'after.png')
            assert not model.received, 'Draft submitted without Enter'
            w.warp_pointer(560, 710)
            for event in (X.ButtonPress, X.ButtonRelease):
                xtest.fake_input(display, event, 1)
            display.sync()
            sleep(.3)
            key('Return')
            wait_for(lambda: any('draft' in s for s in model.received))
            sleep(1)
            screenshot(w, output/'reply.png')
            assert sum('draft' in s for s in model.received) == 1
            w.warp_pointer(89, 138)
            for event in (X.ButtonPress, X.ButtonRelease):
                xtest.fake_input(display, event, 1)
            display.sync()
            sleep(1)
            screenshot(w, output/'plugins.png')
            w.warp_pointer(420, 133)
            for event in (X.ButtonPress, X.ButtonRelease):
                xtest.fake_input(display, event, 1)
            display.sync()
            for letter in 'schedule':
                key(letter)
            sleep(.4)
            screenshot(w, output/'plugin-search.png')
            print('New bundled Host, restored draft, exactly one explicit submit')
        finally:
            if proc.poll() is None and 'w' in locals():
                w.send_event(protocol.event.ClientMessage(window=w, client_type=display.intern_atom('WM_PROTOCOLS'),
                             data=(32,[display.intern_atom('WM_DELETE_WINDOW'),X.CurrentTime,0,0,0])))
                display.sync()
            assert proc.wait(timeout=12) == 0


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--native', type=Path, default=APP)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as home, http.server.HTTPServer(('127.0.0.1',0),Model) as model:
        model.received = []
        threading.Thread(target=model.serve_forever, daemon=True).start()
        try:
            run(args.native.resolve(), Path(home), model, args.output)
        finally:
            model.shutdown()
