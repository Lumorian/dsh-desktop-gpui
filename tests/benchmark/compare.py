"""Linux black-box benchmark. Drive only clients on a private X server."""
import argparse
from contextlib import closing, contextmanager
import ctypes
import hashlib
import http.client
import http.server
import json
import os
from pathlib import Path
import re
import select
import shutil
import socket
import struct
import subprocess
import tempfile
import threading
from time import monotonic as now, sleep
import urllib.parse
import uuid

from PIL import Image
from Xlib import X, display, protocol
from Xlib.ext import xtest

ROOT = Path(__file__).resolve().parents[2]
APP = ROOT / 'dist/DSH-Desktop-linux-x64/dsh-desktop-gpui'
WIDTH, HEIGHT = 920, 800
DISPLAY_START_TIMEOUT = 10
DISPLAY_STOP_GRACE = 1
DSH = shutil.which('dsh')


class Model(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def deltas(self):
        yield {'role':'assistant'}
        if isinstance(self.server.answer, list):
            self.server.ready.set()
            if not self.server.go.wait(12):
                raise TimeoutError('Client did not arm observer')
            start = now()
            for n, line in enumerate(self.server.answer):
                sleep(max(0, start + n*.04 - now()))
                self.server.sent.append(now())
                yield {'content':line}
        else:
            yield {'content':self.server.answer}
        yield {}

    def do_POST(self):
        self.rfile.read(int(self.headers['Content-Length']))
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.end_headers()
        for delta in self.deltas():
            item = dict(id='test', object='chat.completion.chunk', created=1, model='echo',
                        choices=[dict(index=0, delta=delta, finish_reason=None if delta else 'stop')])
            self.wfile.write(('data: ' + json.dumps(item) + '\n\n').encode())
        self.wfile.write(b'data: [DONE]\n\n')


class Server:
    def __init__(self, url):
        self.url = url
        parsed = urllib.parse.urlparse(url)
        self.http = http.client.HTTPConnection('127.0.0.1', parsed.port, timeout=60)
        self.headers = {'Origin': f'http://127.0.0.1:{parsed.port}', 'Content-Type': 'application/json'}
        self.http.request('GET', '/connect?' + parsed.query + '&interactions=none', headers=self.headers)
        response = self.http.getresponse()
        assert response.status == 302
        self.headers['Cookie'] = response.headers['set-cookie'].split(';')[0]
        response.read()

    def call(self, method, **args):
        body = dict(type='client-request', rpcId=str(uuid.uuid4()), method=method, payload=dict(args=args))
        self.http.request('POST', '/api/' + method, json.dumps(body), headers=self.headers)
        response = self.http.getresponse()
        assert response.status == 200, (method, response.status)
        result = json.loads(response.read())['result']
        if not result['ok']:
            raise RuntimeError(method, result['error']['message'][:200])
        return result.get('value')

    def create(self, model, home, turns, title):
        sid = self.call('session/create', request=dict(cwd=str(home)))['sessionId']
        self.call('session/selectModel', request=dict(sessionId=sid, provider='local-test', model='echo'))
        for turn in range(turns):
            # Both sessions have identical visible suffixes, including the line numbers.
            n = turn - turns + 1000
            model.answer = (f'第 {n} 组执行结果\n\n' + '\n'.join(
                f'{n}.{i}  记录已写入工作区，等待下一批事件。检查 history_{n}_{i}.json 的读取结果。'
                for i in range(6)) + '\n\n复核完成，保留现有配置。')
            self.call('session/prompt', request=dict(sessionId=sid, requestId=str(uuid.uuid4()),
                      mode='queue', content=[dict(type='text', text=f'请检查第 {n} 组会话记录，并列出所有处理步骤。')]))
            state = self.call('session/wait', request=dict(sessionId=sid, maxMessages=1, timeoutMs=20000))
            assert state['reason'] == 'idle'
            if (turn + 1) % 50 == 0:
                print('seed', title, turn + 1, flush=True)
        self.call('session/rename', request=dict(sessionId=sid, title=title))
        return sid


@contextmanager
def server(home, env):
    with http.server.HTTPServer(('127.0.0.1', 0), Model) as model:
        threading.Thread(target=model.serve_forever, daemon=True).start()
        subprocess.run([DSH, 'web', '--help'], cwd=home, env=env, check=True, stdout=subprocess.DEVNULL)
        (home / 'profiles/web/cordis.patch.yml').write_text(f"""- id: llm-pi-ai
  config:
    providers:
      local-test:
        apiKeyEnv: MOCK_DSH_KEY
        api: openai-completions
        baseURL: http://127.0.0.1:{model.server_port}/v1
        models:
          - id: echo
""")
        with subprocess.Popen([DSH, 'web', '--host', '127.0.0.1', '--port', '0', '--no-open'],
                              env=env, cwd=home, text=True, stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT) as child:
            try:
                for line in child.stdout:
                    match = re.search(r'http://127\.0\.0\.1:\d+/\?token=\S+', line)
                    if match:
                        threading.Thread(target=list_drain, args=(child.stdout,), daemon=True).start()
                        yield Server(match.group()), model
                        break
                else:
                    raise RuntimeError('dsh web exited before startup')
            finally:
                child.terminate()
                model.shutdown()


def list_drain(stream):
    for _ in stream:
        pass


def clear_caps_lock(d):
    # Xwayland can inherit Caps Lock from the compositor. An XTEST keypress
    # before the first window gets focus need not change the XKB lock.
    root = d.screen().root
    if not root.query_pointer().mask & X.LockMask:
        return
    name = d.get_display_name()
    if not name or name == os.environ.get('DISPLAY'):
        raise RuntimeError('A separate X display is required')
    x11 = ctypes.CDLL('libX11.so.6')
    x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
    x11.XOpenDisplay.restype = ctypes.c_void_p
    x11.XkbLockModifiers.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_uint, ctypes.c_uint]
    x11.XSync.argtypes = [ctypes.c_void_p, ctypes.c_int]
    x11.XCloseDisplay.argtypes = [ctypes.c_void_p]
    conn = x11.XOpenDisplay(name.encode())
    if not conn:
        raise RuntimeError('Could not connect to the test display')
    try:
        ok = x11.XkbLockModifiers(conn, 0x0100, X.LockMask, 0)  # XkbUseCoreKbd
        x11.XSync(conn, 0)
        if not ok or root.query_pointer().mask & X.LockMask:
            raise RuntimeError('Could not clear Caps Lock on the test display')
    finally:
        x11.XCloseDisplay(conn)


def display_server(env):
    backend = env.get('DSH_TEST_DISPLAY', 'xvfb')
    if backend == 'xvfb':
        if not shutil.which('Xvfb'):
            raise RuntimeError('Install Xvfb for background tests or explicitly set '
                               'DSH_TEST_DISPLAY=xwayland for a visible test desktop')
        return 'Xvfb'
    if backend == 'xwayland':
        return 'Xwayland'
    raise ValueError('DSH_TEST_DISPLAY must be xvfb or xwayland')


@contextmanager
def display_environment(env, **changes):
    previous = {key: env.get(key) for key in changes}

    def apply(values):
        for key, value in values.items():
            if value is None:
                env.pop(key, None)
            else:
                env[key] = value

    try:
        apply(changes)
        yield
    finally:
        apply(previous)


@contextmanager
def screen(home, env, *, browser=False):
    # A rootful Xwayland window can be tiled to fill the user's monitor while
    # the test client stays at (0, 0). Keep automation off the desktop by default.
    server = display_server(env)
    if server == 'Xvfb':
        # Chrome opens at 1200px before switching to the test viewport.
        size = '1400x980' if browser else f'{WIDTH}x{HEIGHT}'
        options = ['-screen', '0', size + 'x24']
    else:
        options = ['-geometry', '1400x980']

    def field(data):
        return struct.pack('>H', len(data)) + data

    auth = home / 'display.auth'
    auth.write_bytes(struct.pack('>H', 256) + field(socket.gethostname().encode()) + field(b'') + field(b'MIT-MAGIC-COOKIE-1') + field(os.urandom(16)))
    rd, wr = os.pipe()
    command = [server, '-displayfd', str(wr), '-auth', str(auth),
               '-noreset', '-nolisten', 'tcp', *options]
    with (
        os.fdopen(rd, 'rb') as reader,
        os.fdopen(wr, 'wb') as writer,
        subprocess.Popen(command, pass_fds=[wr], stderr=subprocess.DEVNULL) as proc,
    ):
        try:
            writer.close()
            if not select.select([reader], [], [], DISPLAY_START_TIMEOUT)[0]:
                raise TimeoutError(f'{server} did not report a display number')
            number = reader.read1(64).decode().strip()
            if not number.isdecimal() or ':' + number == os.environ.get('DISPLAY'):
                raise RuntimeError(f'A separate {server} display is required')
            with display_environment(env, DISPLAY=':' + number, XAUTHORITY=str(auth),
                                     WAYLAND_DISPLAY=None, WAYLAND_SOCKET=None):
                # python-xlib reads the cookie from the driver's environment.
                with display_environment(os.environ, XAUTHORITY=str(auth)):
                    connection = display.Display(env['DISPLAY'])
                with closing(connection) as d:
                    if not d.has_extension('XTEST'):
                        raise RuntimeError(f'{server} does not support XTEST')
                    # XOpenDisplay may need a second connection with the same cookie.
                    with display_environment(os.environ, XAUTHORITY=str(auth)):
                        clear_caps_lock(d)
                    print(server, d.screen().width_in_pixels, d.screen().height_in_pixels, flush=True)
                    yield d
        finally:
            # Popen.__exit__ waits indefinitely if a stuck server ignores SIGTERM.
            proc.terminate()
            try:
                proc.wait(timeout=DISPLAY_STOP_GRACE)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait()


def window(d):
    for _ in range(120):
        for w in d.screen().root.query_tree().children:
            if w.get_attributes().map_state == X.IsViewable and w.get_geometry().width > 600:
                w.set_input_focus(X.RevertToPointerRoot, X.CurrentTime)
                d.sync()
                return w
        sleep(.1)
    raise RuntimeError('No mapped window on private display')


def screenshot(w, path):
    g = w.get_geometry()
    raw = w.get_image(0, 0, g.width, g.height, X.ZPixmap, 0xffffffff)
    Image.frombytes('RGB', (g.width, g.height), raw.data, 'raw', 'BGRX').save(path)


@contextmanager
def client(kind, home, env, d, api, sid, title, app):
    if kind != 'web':
        cmd = [app.resolve()]
        launch = dict(env, DSH_SESSION=sid, DSH_WEB_URL=api.url)
    else:
        cmd = ['node', Path(__file__).with_name('chrome.cjs')]
        launch = dict(env, BENCH_TITLE=title, BENCH_W=str(WIDTH), BENCH_H=str(HEIGHT),
                      BENCH_URL=api.url, BENCH_PROFILE=str(home / ('chrome-' + str(uuid.uuid4()))))
    with subprocess.Popen(cmd, env=launch, cwd=home, text=True, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE) as proc:
        try:
            if kind == 'web':
                status = proc.stdout.readline()
                if not status:
                    raise RuntimeError('Chrome startup failed')
                info = json.loads(status)
                print('chrome', info, flush=True)
            w = window(d)
            if kind != 'web':
                w.configure(x=0, y=0, width=WIDTH, height=HEIGHT)
                d.sync()
            sleep(2)
            if kind != 'web':
                # dsh web collapses its sidebar at this viewport. Match its
                # 680 px maximum message width with the native sidebar closed.
                w.warp_pointer(257, 36)
                d.sync()
                xtest.fake_input(d, X.ButtonPress, 1)
                xtest.fake_input(d, X.ButtonRelease, 1)
                d.sync()
                sleep(.5)
            g = w.get_geometry()
            print(kind, title, 'window', g.x, g.y, g.width, g.height, flush=True)
            yield w, proc
        finally:
            if proc.poll() is None:
                if kind == 'web':
                    proc.stdin.close()
                elif 'w' in locals():
                    w.send_event(protocol.event.ClientMessage(window=w, client_type=d.intern_atom('WM_PROTOCOLS'),
                                 data=(32, [d.intern_atom('WM_DELETE_WINDOW'), X.CurrentTime, 0, 0, 0])))
                    d.sync()
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    proc.terminate()


def process_stats(pid, chrome):
    """Read only our client's tree. Chrome's driver and the separate host are excluded."""
    tree = {}
    for p in Path('/proc').glob('[0-9]*/stat'):
        try:
            fields = p.read_text().rsplit(')', 1)[1].split()
            tree[int(p.parent.name)] = (int(fields[1]), int(fields[11]) + int(fields[12]))
        except (OSError, ValueError, IndexError):
            continue
    ids = {pid}
    while more := {i for i, (parent, _) in tree.items() if parent in ids} - ids:
        ids.update(more)
    if chrome:
        ids.remove(pid)
    ticks = sum(tree[i][1] for i in ids)
    return ids, ticks / os.sysconf('SC_CLK_TCK')


def memory(ids):
    pss = rss = count = 0
    for i in ids:
        path = Path('/proc') / str(i)
        rss += int((path/'statm').read_text().split()[1]) * os.sysconf('SC_PAGE_SIZE') / 1024
        try:
            data = (path/'smaps_rollup').read_text()
            pss += int(re.search(r'^Pss:\s+(\d+)', data, re.M)[1])
            count += 1
        except OSError:
            pass
    return dict(pss_mib=round(pss/1024,1) if count == len(ids) else None,
                rss_sum_mib=round(rss/1024,1), processes=len(ids), readable=count)


def percentile(values, p):
    if not values:
        return None
    return round(sorted(values)[(p*len(values)+99)//100-1], 2)


def measure(kind, d, w, proc, rounds, out):
    # Observe the same strip of transcript away from hover controls and text caret.
    g = w.get_geometry()
    top = 87 if kind == "web" else 0
    assert g.width >= WIDTH and top >= 0
    w.warp_pointer(718, top + 416)
    d.sync()

    def grab():
        return w.get_image(358, top + 150, 92, 440, X.ZPixmap, 0xffffffff).data

    def wheel(button):
        xtest.fake_input(d, X.ButtonPress, button)
        xtest.fake_input(d, X.ButtonRelease, button)
        d.flush()

    def single(button):
        baseline = grab()
        t0 = now()
        wheel(button)
        while now() - t0 < .250:
            if grab() != baseline:
                return round(1000*(now()-t0), 3)
            sleep(.0015)
        return None

    sleep(.4)
    for _ in range(3):
        wheel(4)
        sleep(.24)
    screenshot(w, out/'warm.png')
    sleep(.2)
    reference = grab()
    sleep(.15)
    assert reference == grab(), 'Transcript changing while idle'
    def stats():
        return process_stats(proc.pid, kind == 'web')

    result = dict(memory=memory(stats()[0]), rounds=[])
    for trial in range(rounds):
        latencies = []
        for button in [4,5] * 10:
            start = now()
            latencies.append(single(button))
            sleep(max(.01, start + .25 - now()))
        lat = [v for v in latencies if v is not None]
        print('wheel', trial, len(lat), percentile(lat,50), percentile(lat,95), flush=True)
        assert len(lat) >= 18, 'No movement after wheel'
        # 240 identical X11 detents in four seconds. Record changed pixels,
        # not animation callbacks. Chrome can animate one detent over many frames.
        last = grab()
        events, frames, reads = [], [], []
        ids, cpu = stats()
        t0 = now()
        while (t := now() - t0) < 4:
            n = len(events)
            if n < 240 and t >= n/60:
                wheel(4 if n//10%2 == 0 else 5)
                events.append(round(t*1000,3))
            current = grab()
            reads.append(round((now()-t0)*1000,3))
            if current != last:
                frames.append(reads[-1])
                last = current
            sleep(.002)
        duration = now()-t0
        after, cpu_end = stats()
        cpu_pct = round(100*(cpu_end-cpu)/duration, 2) if ids == after else None
        gaps = [round(b-a,3) for a,b in zip(frames,frames[1:])]
        samples = [b-a for a,b in zip(reads,reads[1:])]
        print('scroll', len(events), len(frames), percentile(gaps,95), cpu_pct, flush=True)
        assert len(events)>=235 and len(frames)>60
        result['rounds'].append(dict(wheel_ms=latencies, input_ms=events, change_ms=frames,
            cpu_percent=cpu_pct, sample_p95_ms=percentile(samples,95), samples=len(reads)))
        sleep(.45)
    result['after_memory'] = memory(stats()[0])
    return result


def stream(kind, w, proc, api, model, sid, rounds):
    """The local SSE source holds output until after subscription and prompt rendering."""
    data = dict(memory=memory(process_stats(proc.pid, kind == 'web')[0]), rounds=[])
    for trial in range(rounds):
        model.ready = threading.Event()
        model.go = threading.Event()
        model.sent = []
        model.answer = [f'{n:03} · 在工作区检查日志和配置，处理第 {n:03} 组本地会话记录。\n\n' for n in range(120)]
        api.http.close()  # The host may have expired the previous keep-alive during UI setup.
        api.call('session/prompt', request=dict(sessionId=sid, mode='queue',
                 requestId=str(uuid.uuid4()), content=[dict(type='text', text='输出测试结果。')]))
        if not model.ready.wait(10):
            raise TimeoutError("No request reached the local streaming provider")
        sleep(.65)
        top = 87 if kind == 'web' else 0

        # Include the changing line numbers even after identical paragraphs scroll.
        def read():
            return w.get_image(110, top+498, 245, 150, X.ZPixmap, 0xffffffff).data

        last = read()
        ids, cpu = process_stats(proc.pid, kind == 'web')
        frames, reads = [], []
        start = now()
        model.go.set()
        while now() - start < 4.8:
            current = read()
            reads.append(round(1000*(now()-start),3))
            if current != last:
                frames.append(reads[-1])
                last = current
            sleep(.002)
        duration = now() - start
        after, cpu_end = process_stats(proc.pid, kind == 'web')
        state = api.call('session/wait', request=dict(sessionId=sid, maxMessages=1, timeoutMs=10000))
        assert state['reason'] == 'idle' and len(model.sent) == 120
        events = [round(1000*(t-start),3) for t in model.sent]
        polls = [b-a for a,b in zip(reads,reads[1:])]
        cpu_pct = round(100*(cpu_end-cpu)/duration,2) if ids == after else None
        print('stream',kind,trial,len(events),len(frames),cpu_pct,flush=True)
        data['rounds'].append(dict(input_ms=events, change_ms=frames, cpu_percent=cpu_pct,
                                  sample_p95_ms=percentile(polls,95),samples=len(reads)))
        sleep(1)
    data['after_memory'] = memory(process_stats(proc.pid, kind == 'web')[0])
    return data


def compare_positions(output, title):
    # Ignore the header, sidebar, controls and caret. The fixed benchmark
    # transcript should be stationary when each of these captures is taken.
    def body(kind, stage):
        path = output / f'{title}-{kind}' / f'{stage}.png'
        with Image.open(path) as frame:
            return frame.crop((150, 120, 800, 560)).tobytes()

    result = {stage: body('baseline', stage) == body('gpui', stage)
              for stage in ('start', 'warm', 'end')}
    for kind in ('baseline', 'gpui'):
        result[kind + '_returned_to_warm'] = body(kind, 'warm') == body(kind, 'end')
    return result


def digest(binary):
    with binary.open('rb') as f:
        return hashlib.file_digest(f, 'sha256').hexdigest()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--native', type=Path, default=APP)
    parser.add_argument('--baseline', type=Path, help='Compare against a previous desktop build instead of Chrome')
    parser.add_argument('--case', choices=['long', 'short', 'stream'], default='long')
    parser.add_argument('--turns', type=int, default=200)
    parser.add_argument('--rounds', type=int, default=3)
    parser.add_argument('--output', type=Path, required=True)
    args = parser.parse_args()
    if not args.native.is_file() or (args.baseline and not args.baseline.is_file()) or not DSH:
        parser.error("Install local dsh and unpack the Linux x64 release in dist first")
    if not 1 <= args.turns <= 1000 or args.rounds < 1:
        parser.error("Expected 1–1000 turns and at least one round")
    if any(args.output.glob('*/result.json')):
        parser.error('Use a fresh output directory to avoid mixing runs')
    args.output.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as temp:
        home = Path(temp)
        env = dict(os.environ, DSH_HOME=temp, DSH_PROFILE='web', MOCK_DSH_KEY='test')
        backend = display_server(env)
        for name in ['DSH_BIN','DSH_WEB_URL','DSH_SESSION','DEEPSEEK_API_KEY','OPENAI_API_KEY','ANTHROPIC_API_KEY']:
            env.pop(name, None)
        with server(home, env) as (api, model):
            api.call('workspace/create', request=dict(path=str(home)))
            # Appending a stream mutates a session. Give both clients separate
            # 200-turn fixtures with byte-for-byte identical message bodies.
            if args.case == 'stream':
                fixtures = [('Native', args.turns), ('Browser', args.turns)]
                clients = [('Native','gpui'), ('Browser','web')]
            elif args.case == 'short':
                fixtures = [('Short', 12)]
                clients = [('Short','gpui'),('Short','web')]
            else:
                fixtures = [('Short', 12), ('Long', args.turns)]
                clients = [('Long','web'),('Long','gpui')]
            if args.baseline:
                clients = [(title, 'baseline' if kind == 'web' else kind) for title, kind in clients]
            sessions = {title: api.create(model, home, turns, title)
                        for title, turns in fixtures}
            counts = {}
            for title, sid in sessions.items():
                files = [f for f in (home/'sessions').glob('*/*') if f.name == sid]
                counts[title] = sum(f.stat().st_size for root in files for f in root.rglob('*') if f.is_file())
            meta = dict(case=args.case, turns=dict(fixtures), session_bytes=counts,
                        viewport=[WIDTH,HEIGHT], display_server=backend, rounds=args.rounds,
                        host=subprocess.check_output([DSH, '--version'],env=env,text=True).strip(),
                        node=subprocess.check_output(['node','--version'],text=True).strip(),
                        chrome=None if args.baseline else subprocess.check_output([env.get("CHROME","/opt/google/chrome/chrome"),'--version'],text=True,stderr=subprocess.DEVNULL).strip())
            meta['native_sha256'] = digest(args.native)
            if args.baseline:
                meta['baseline_sha256'] = digest(args.baseline)
            (args.output/'meta.json').write_text(json.dumps(meta,indent=2)+'\n')
            print('sessions ready',meta,flush=True)
            with screen(home, env, browser=not args.baseline) as d:
                for title, kind in clients:
                    out = args.output / (title + '-' + kind)
                    out.mkdir(exist_ok=True)
                    app = args.baseline if kind == 'baseline' else args.native
                    with client(kind, home, env, d, api, sessions[title], title, app) as (w, proc):
                        screenshot(w, out/'start.png')
                        if args.case == 'stream':
                            data = stream(kind, w, proc, api, model, sessions[title], args.rounds)
                        else:
                            data = measure(kind, d, w, proc, args.rounds, out)
                        screenshot(w, out/'end.png')
                        (out/'result.json').write_text(json.dumps(data,indent=2)+'\n')
                        print('memory',data['memory'],flush=True)
            if args.baseline and args.case != 'stream':
                matches = compare_positions(args.output, clients[0][0])
                print('same transcript pixels', matches, flush=True)
                (args.output / 'positions.json').write_text(json.dumps(matches, indent=2) + '\n')


if __name__ == '__main__':
    main()
