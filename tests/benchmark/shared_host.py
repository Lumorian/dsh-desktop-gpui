"""Linux: attach to the system dsh web, then launch the desktop again without its URL."""
import argparse
import os
from pathlib import Path
import subprocess
import tempfile
from time import sleep

from Xlib import X, XK
from Xlib.ext import xtest
from compare import APP, DSH, client, screen, server, window
from recovery import wait_for


def check(app, home):
    env = dict(os.environ, HOME=str(home), DSH_HOME=str(home), DSH_PROFILE='web',
               MOCK_DSH_KEY='test', DSH_TELEMETRY_DISABLED='1')
    for name in ('DSH_BIN', 'DSH_RUNTIME', 'DSH_WEB_URL', 'DSH_SESSION', 'NODE_OPTIONS',
                 'NODE_PATH', 'DEEPSEEK_API_KEY', 'OPENAI_API_KEY', 'ANTHROPIC_API_KEY'):
        env.pop(name, None)
    with server(home, env) as (api, model), screen(home, env) as display:
        first = api.create(model, home, 1, 'First')
        second = api.create(model, home, 1, 'Second')
        with client('gpui', home, env, display, api, first, 'Shared', app) as (w, proc):
            subprocess.run([app], env=dict(env, DSH_SESSION=second), cwd=home, check=True, timeout=10)
            assert window(display).id == w.id and proc.poll() is None
            sleep(1)
            w.warp_pointer(460, 710)
            for event in (X.ButtonPress, X.ButtonRelease):
                xtest.fake_input(display, event, 1)
            display.sync()
            model.answer = 'shared-desktop-reply'
            for name in [*'ping', 'Return']:
                code = display.keysym_to_keycode(XK.string_to_keysym(name))
                for event in (X.KeyPress, X.KeyRelease):
                    xtest.fake_input(display, event, code)
                display.sync()
                sleep(.06)

            def replied(sid):
                page = api.call('session/page', request=dict(
                    address=dict(kind='session', sessionId=sid), maxMessages=6))
                return model.answer in str(page)

            wait_for(lambda: replied(second))
            assert not replied(first)
        assert proc.returncode == 0
        assert replied(second), 'Desktop shutdown interrupted the external service'
        assert all(p.stat().st_size == 0 for p in (home/'desktop-gpui').rglob('*') if p.is_file())
        api.http.close()
        print('External host reused, correct session received reply, host survived desktop close')


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--native', type=Path, default=APP)
    args = parser.parse_args()
    if not DSH:
        parser.error('The system dsh command is required for this test')
    with tempfile.TemporaryDirectory() as directory:
        check(args.native.resolve(), Path(directory))
