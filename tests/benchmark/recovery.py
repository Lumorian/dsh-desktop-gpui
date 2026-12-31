"""Linux only: recover a draft and immediately reopen the last window."""
import argparse
import http.server
import json
import os
from pathlib import Path
import re
import select
import shlex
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


def hosts(proc, app):
    """Find the actual Node service, also behind a supervisor and a script."""
    assert proc.poll() is None
    pending = [proc.pid]
    found = set()
    while pending:
        for path in Path(f'/proc/{pending.pop()}/task').glob('*/children'):
            try:
                for pid in map(int, path.read_text().split()):
                    if Path(f'/proc/{pid}/exe').resolve() == app.parent/'runtime/bin/node':
                        found.add(pid)
                    else:
                        pending.append(pid)
            except FileNotFoundError:
                continue
    return found


def seed(home, env, runtime, port):
    profile = env['DSH_PROFILE']
    cli = [runtime/'bin/node', runtime/'node_modules/@deepseek-ai/dsh/lib/bin.js', '--profile', profile]
    subprocess.run([*cli, '--from-default-profile', 'web', '--help'], cwd=home, env=env,
                   stdout=subprocess.DEVNULL, check=True)
    (home/'profiles'/profile/'cordis.patch.yml').write_text(f"""- id: llm-pi-ai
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
    env = dict(os.environ, HOME=str(home), DSH_HOME=str(home), DSH_PROFILE='work team',
               MOCK_DSH_KEY='test', PATH=str(home/'empty'), DSH_TELEMETRY_DISABLED='1')
    for name in ('DSH_BIN','DSH_RUNTIME','DSH_WEB_URL','DSH_SESSION','NODE_OPTIONS','NODE_PATH',
                 'DEEPSEEK_API_KEY','OPENAI_API_KEY','ANTHROPIC_API_KEY'):
        env.pop(name, None)
    env['DSH_SESSION'] = seed(home, env, runtime, model.server_port)
    with screen(home, env) as display, subprocess.Popen([app], env=env, cwd=home) as proc:
        def child(desktop=proc):
            found = hosts(desktop, app)
            assert len(found) <= 1, 'Multiple bundled Hosts'
            return next(iter(found), None)

        def close(view):
            view.send_event(protocol.event.ClientMessage(window=view, client_type=display.intern_atom('WM_PROTOCOLS'),
                            data=(32, [display.intern_atom('WM_DELETE_WINDOW'), X.CurrentTime, 0, 0, 0])))
            display.sync()

        def click(view, x, y):
            view.warp_pointer(x, y)
            for event in (X.ButtonPress, X.ButtonRelease):
                xtest.fake_input(display, event, 1)
            display.sync()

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
            click(w, 560, 710)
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
            click(w, 560, 710)
            sleep(.3)
            key('Return')
            wait_for(lambda: any('draft' in s for s in model.received))
            sleep(1)
            screenshot(w, output/'reply.png')
            assert sum('draft' in s for s in model.received) == 1
            click(w, 89, 138)
            sleep(1)
            screenshot(w, output/'plugins.png')
            click(w, 420, 133)
            for letter in 'schedule':
                key(letter)
            sleep(.4)
            screenshot(w, output/'plugin-search.png')
            print('New bundled Host, restored draft, exactly one explicit submit')

            # Launch as soon as the window disappears, before waiting for shutdown.
            previous = child()
            assert previous
            close(w)
            deadline = monotonic() + 5
            while w.id in {v.id for v in display.screen().root.query_tree().children}:
                assert monotonic() < deadline, 'Window did not close'
                sleep(.002)
            with subprocess.Popen([app], env=env, cwd=home) as reopened:
                try:
                    assert proc.wait(timeout=12) == 0
                    assert not Path(f'/proc/{previous}').exists(), 'Old Host survived'
                    wait_for(lambda: child(reopened))
                    view = window(display)
                    view.configure(x=0, y=0, width=920, height=800)
                    display.sync()
                    sleep(4)
                    click(view, 560, 710)
                    for letter in [*'resumecheck', 'Return']:
                        key(letter)
                    wait_for(lambda: any('resumecheck' in s for s in model.received))
                    visible = [v.id for v in display.screen().root.query_tree().children
                               if v.get_attributes().map_state == X.IsViewable and v.get_geometry().width > 600]
                    assert visible == [view.id] and child(reopened)
                    print('Immediate reopen left one usable window and one Host for work team')
                finally:
                    if reopened.poll() is None and 'view' in locals():
                        close(view)
                    assert reopened.wait(timeout=12) == 0
        finally:
            if proc.poll() is None and 'w' in locals():
                close(w)
            assert proc.wait(timeout=12) == 0

        # Start on the home screen so the only socket is the interaction mux.
        # Use the same bundled Node and profile with a disposable test hook.
        hook = Path(__file__).resolve().with_name('hold_rpc.cjs').as_uri()
        wrapper = home/'test-dsh'
        command = [str(runtime/'bin/node'), '--import=' + hook,
                   str(runtime/'node_modules/@deepseek-ai/dsh/lib/bin.js')]
        wrapper.write_text('#!/bin/sh\nexec ' + shlex.join(command) + ' "$@"\n')
        wrapper.chmod(0o700)
        opened = home/'opened'
        opener = home/'xdg-open'
        opener.write_text('#!/bin/sh\necho opened >> "$HOME/opened"\n')
        opener.chmod(0o700)
        env.update(PATH=str(home), DBUS_SESSION_BUS_ADDRESS='unix:path=' + str(home/'no-bus'))
        plain = dict(env, DSH_BIN=str(wrapper))
        plain.pop('DSH_SESSION')
        count, drop = home/'count-mux', home/'drop-mux'
        reject, hold = home/'reject-mux', home/'hold-mux'
        count.touch()
        drop.touch()
        with subprocess.Popen([app], env=plain, cwd=home) as owner:
            view = window(display)
            view.configure(x=0, y=0, width=920, height=800)
            display.sync()
            try:
                pid = wait_for(lambda: child(owner))
                subprocess.run([app], cwd=home, env=plain, timeout=12, check=True)
                assert count.stat().st_size == 1
                drop.unlink()
                sleep(2)
                reject.touch()
                failed = subprocess.run([app], cwd=home, env=env, capture_output=True, text=True, timeout=12)
                assert failed.returncode == 1 and '未响应' in failed.stderr
                assert child(owner) == pid and count.stat().st_size == 2
                reject.unlink()
                drop.touch()
                subprocess.run([app], cwd=home, env=plain, timeout=12, check=True)
                sleep(.6)
                assert child(owner) == pid and count.stat().st_size == 3, 'Replayed expired session request'

                def requests():
                    return list((home/'desktop-gpui').rglob('activate-*'))

                for outcome in ('cancel', 'timeout', 'accept'):
                    drop.unlink()
                    sleep(1.2)
                    drop.touch()
                    hold.touch()
                    handshakes = count.stat().st_size + 1
                    with subprocess.Popen([app, '--web'], cwd=home, env=env) as sender:
                        try:
                            wait_for(lambda: count.stat().st_size == handshakes)
                            sleep(.4)
                            assert sender.poll() is None, 'Acknowledged before interaction ready'
                            assert [p.suffix for p in requests()] == ['.pending']
                            if outcome == 'cancel':
                                sender.send_signal(signal.SIGINT)
                                assert sender.wait(timeout=5) == -signal.SIGINT
                            elif outcome == 'timeout':
                                assert sender.wait(timeout=10) == 1
                            assert not opened.exists()
                        finally:
                            hold.unlink()
                        if outcome == 'accept':
                            assert sender.wait(timeout=10) == 0
                        else:
                            sleep(1)
                            assert not opened.exists() and not requests()
                            assert count.stat().st_size == handshakes, 'Replayed cancelled session'
                        assert child(owner) == pid
                wait_for(lambda: count.stat().st_size == handshakes + 1)  # Target session follow.
                wait_for(opened.exists)
                assert opened.read_text().splitlines() == ['opened'] and not requests()
                assert child(owner) == pid and window(display).id == view.id
                sleep(1)
                click(view, 560, 710)
                for name in [*'reconnected', 'Return']:
                    key(name)
                wait_for(lambda: any('reconnected' in s and 'resumecheck' in s for s in model.received))
                assert child(owner) == pid
                print('Interrupted and expired launches discarded, fresh launch opened the session and web once')

                # Fail a permission change, then reconnect while browsing plugins.
                sleep(1)
                click(view, 560, 710)
                for name in 'helddraft':
                    key(name)
                click(view, 411, 757)
                sleep(.4)
                reject_setting = home/'hold'
                reject_setting.touch()
                try:
                    click(view, 370, 200)
                    wait_for((home/'hold.waiting').exists)
                finally:
                    reject_setting.unlink()
                sleep(.6)
                click(view, 85, 139)
                sleep(.8)

                def heading():
                    return view.get_image(305, 12, 250, 45, X.ZPixmap, 0xffffffff).data

                plugins = heading()
                drop.unlink()
                sleep(1.5)
                subprocess.run([app], cwd=home, env=plain, timeout=12, check=True)
                wait_for(lambda: count.stat().st_size == handshakes + 3)
                sleep(.8)
                assert child(owner) == pid and heading() == plugins
                subprocess.run([app], cwd=home, env=env, timeout=12, check=True)
                wait_for(lambda: heading() != plugins)
                click(view, 560, 710)
                key('Return')
                sleep(1)
                assert not any('helddraft' in s for s in model.received)
                click(view, 411, 757)
                sleep(.4)
                click(view, 370, 200)
                sleep(.8)
                click(view, 560, 710)
                key('Return')
                wait_for(lambda: any('helddraft' in s for s in model.received))
                assert child(owner) == pid and count.stat().st_size == handshakes + 3
                print('Reconnect preserved plugins and blocked the draft until read-only was confirmed')
            finally:
                if owner.poll() is None:
                    close(view)
                assert owner.wait(timeout=12) == 0

        # The shell deliberately waits for Node instead of replacing itself.
        # Pin the actual service so a recycled PID cannot satisfy the check.
        wrapper.write_text('#!/bin/sh\n' + shlex.join(command) + ' "$@"\nexit $?\n')
        scripted = dict(env, DSH_BIN=str(wrapper))
        lease, = (home/'desktop-gpui').rglob('owner.lock')
        for start, termination, supervisor in [
                (env, signal.SIGTERM, None), (env, signal.SIGKILL, None),
                (scripted, None, None), (scripted, signal.SIGKILL, None),
                (scripted, None, signal.SIGSTOP), (scripted, None, signal.SIGKILL)]:
            with subprocess.Popen([app], env=start, cwd=home) as desktop:
                fd = None
                try:
                    pid = wait_for(lambda: child(desktop))
                    fd = os.pidfd_open(pid)
                    subprocess.run([app], cwd=home, env=env, timeout=12, check=True)
                    assert child(desktop) == pid
                    holds_lease = any(f.resolve() == lease for f in Path(f'/proc/{pid}/fd').iterdir())
                    assert holds_lease == ('DSH_BIN' not in start)
                    if supervisor:
                        leader = os.getpgid(pid)
                        monitor = os.pidfd_open(leader)
                        try:
                            assert Path(f'/proc/{leader}/exe').resolve() == app
                            assert b'--supervise-harness' in Path(f'/proc/{leader}/cmdline').read_bytes()
                            signal.pidfd_send_signal(monitor, supervisor)
                            if supervisor == signal.SIGSTOP:
                                wait_for(lambda: 'State:\tT' in Path(f'/proc/{leader}/status').read_text())
                            else:
                                assert select.select([monitor], [], [], 3)[0]
                        finally:
                            os.close(monitor)
                    if termination:
                        desktop.send_signal(termination)
                        assert desktop.wait(timeout=10) == -termination
                    else:
                        close(window(display))
                        assert desktop.wait(timeout=10) == 0
                        assert select.select([fd], [], [], 0)[0], 'Script left Node running'
                    with subprocess.Popen([app], env=env, cwd=home) as replacement:
                        view = None
                        try:
                            wait_for(lambda: child(replacement))
                            assert select.select([fd], [], [], 0)[0], 'Old Host survived relaunch'
                            subprocess.run([app], cwd=home, env=env, timeout=12, check=True)
                            view = window(display)
                            visible = [v.id for v in display.screen().root.query_tree().children
                                       if v.get_attributes().map_state == X.IsViewable and v.get_geometry().width > 600]
                            assert visible == [view.id] and child(replacement)
                        finally:
                            if replacement.poll() is None:
                                if view is None:
                                    replacement.kill()
                                else:
                                    close(view)
                                    assert replacement.wait(timeout=12) == 0
                finally:
                    if desktop.poll() is None:
                        desktop.kill()
                    if fd is not None:
                        if not select.select([fd], [], [], 1)[0]:
                            signal.pidfd_send_signal(fd, signal.SIGKILL)
                        os.close(fd)
            print('Script' if 'DSH_BIN' in start else 'Bundled', termination.name if termination else 'close',
                  'supervisor ' + supervisor.name if supervisor else '',
                  'stopped the old Host before its replacement started')

        # Leave a stopped helper in the foreground service's process group.
        # Even ignoring TERM must not suppress the one controlled restart.
        helper = home/'helper.pid'
        wrapper.write_text('#!/bin/sh\n'
                           'if [ ! -e "$HOME/helper.pid" ]; then\n'
                           '  (trap "" TERM; exec /bin/sleep 50) </dev/null >/dev/null 2>&1 &\n'
                           '  echo "$!" > "$HOME/helper.pid"\n'
                           'fi\nexec ' + shlex.join(command) + ' "$@"\n')
        with subprocess.Popen([app], env=scripted, cwd=home) as desktop:
            view = window(display)
            service = aux = None
            try:
                subprocess.run([app], env=env, cwd=home, timeout=12, check=True)
                pid = child(desktop)
                sleeper = int(helper.read_text())
                service = os.pidfd_open(pid)
                aux = os.pidfd_open(sleeper)
                assert Path(f'/proc/{sleeper}/exe').resolve() == Path('/bin/sleep').resolve()
                assert os.getpgid(sleeper) == os.getpgid(pid) and child(desktop) == pid
                signal.pidfd_send_signal(aux, signal.SIGSTOP)
                signal.pidfd_send_signal(service, signal.SIGKILL)
                replacement_pid = wait_for(lambda: (new := child(desktop)) and new != pid and new, 7)
                assert select.select([service], [], [], 0)[0] and select.select([aux], [], [], 0)[0]
                subprocess.run([app], env=env, cwd=home, timeout=10, check=True)
                assert window(display).id == view.id and child(desktop) == replacement_pid
                print('Stopped helper reaped, one replacement Host accepted the repeated launch')
            finally:
                for fd in (aux, service):
                    if fd is not None:
                        if not select.select([fd], [], [], 0)[0]:
                            signal.pidfd_send_signal(fd, signal.SIGKILL)
                        os.close(fd)
                if desktop.poll() is None:
                    close(view)
                assert desktop.wait(timeout=12) == 0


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
