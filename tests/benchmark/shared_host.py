"""Linux: attach to the system dsh web, then launch the desktop again without its URL."""
import argparse
from contextlib import contextmanager
import os
from pathlib import Path
import subprocess
import tempfile
from time import sleep

from Xlib import X, XK
from Xlib.ext import xtest
from compare import APP, DSH, client, screen, server, window
from recovery import wait_for


@contextmanager
def hold_write(home, method, start):
    hold = home / ('hold-create' if method == 'session/create' else 'hold')
    waiting = hold.with_suffix('.waiting')
    hold.touch()
    try:
        start()
        wait_for(lambda: waiting.exists() and waiting.read_text() == '/api/' + method)
        yield
    finally:
        hold.unlink()
        waiting.unlink(missing_ok=True)


def check(app, home):
    env = dict(os.environ, HOME=str(home), DSH_HOME=str(home), DSH_PROFILE='web',
               MOCK_DSH_KEY='test', DSH_TELEMETRY_DISABLED='1')
    for name in ('DSH_BIN', 'DSH_RUNTIME', 'DSH_WEB_URL', 'DSH_SESSION', 'NODE_OPTIONS',
                 'NODE_PATH', 'DEEPSEEK_API_KEY', 'OPENAI_API_KEY', 'ANTHROPIC_API_KEY'):
        env.pop(name, None)
    hook = Path(__file__).resolve().with_name('hold_rpc.cjs').as_uri()
    harness_env = dict(env, NODE_OPTIONS='--import=' + hook)
    with server(home, harness_env) as (api, model), screen(home, env) as display:
        first = api.create(model, home, 1, 'First')
        second = api.create(model, home, 1, 'Second')
        third = api.create(model, home, 1, 'Third')
        api.call('workspace/create', request=dict(path=str(home)))
        with client('gpui', home, env, display, api, first, 'Shared', app) as (w, proc):
            def activate(session=''):
                subprocess.run([app], env=dict(env, DSH_SESSION=session), cwd=home, check=True, timeout=10)
                assert window(display).id == w.id and proc.poll() is None

            def click(x, y):
                w.warp_pointer(x, y)
                for event in (X.ButtonPress, X.ButtonRelease):
                    xtest.fake_input(display, event, 1)
                display.sync()
                sleep(.2)

            def compose(text, submit=True, y=710):
                click(460, y)
                for name in [*text, 'Return'] if submit else text:
                    code = display.keysym_to_keycode(XK.string_to_keysym(name))
                    for event in (X.KeyPress, X.KeyRelease):
                        xtest.fake_input(display, event, code)
                    display.sync()
                    sleep(.06)

            def page(sid):
                api.http.close()
                page = api.call('session/page', request=dict(
                    address=dict(kind='session', sessionId=sid), maxMessages=6))
                return str(page)

            def replied(sid):
                return model.answer in page(sid)

            def check_reply(target):
                sessions = [first, second, third]
                wait_for(lambda: any(replied(sid) for sid in sessions))
                assert [sid for sid in sessions if replied(sid)] == [target], model.answer

            model.answer = 'original-prompt-reply'
            with hold_write(home, 'session/prompt', lambda: compose('initial')):
                activate(second)
                activate()  # Raising the window must not clear the queued target.
            check_reply(first)
            sleep(1)
            model.answer = 'after-prompt-reply'
            compose('another')
            check_reply(second)
            print('Submission stayed in First, next message went only to Second')

            sleep(.5)
            compose('guardeddraft', submit=False)
            click(180, 758)  # Access mode
            with hold_write(home, 'permissionPresets/set', lambda: click(330, 200)):
                activate(first)
                activate(third)
            sleep(1)
            model.answer = 'after-rejected-setting'
            compose('retry')
            check_reply(third)
            print('Rejected setting released the last explicit session switch')

            activate(second)
            sleep(1)
            model.answer = 'shared-desktop-reply'
            compose('')
            sleep(1)
            assert 'guardeddraft' not in page(second) and not replied(second)
            click(180, 758)
            click(330, 200)  # Confirm read-only on the original session.
            sleep(.8)
            compose('')
            check_reply(second)
            assert 'guardeddraft' in page(second) and 'guardeddraft' not in page(third)
            print('Only reconfirming read-only on Second released its original draft')

            # A failed first send has no selected session yet. Restore its
            # choices even if the owner has to visit an existing session first.
            def sessions():
                api.http.close()
                return {s['sessionId'] for s in api.call('session/list', _request={})['items']}

            previous = sessions()
            click(42, 23)  # Restore the sidebar, then open the home composer.
            click(104, 86)
            sleep(.6)
            compose('homedraft', submit=False, y=423)
            click(403, 483)
            sleep(.4)
            click(370, 200)
            model.answer = 'home-retry-reply'
            mux = home/'count-mux'
            mux.touch()
            with hold_write(home, 'permissionPresets/set', lambda: compose('', y=423)):
                activate(third)
            wait_for(lambda: mux.stat().st_size == 1)  # Follow Third after the rejection.
            sleep(.6)
            click(104, 86)
            sleep(.6)
            assert all('homedraft' not in page(sid) and not replied(sid) for sid in sessions())
            compose('', y=423)
            wait_for(lambda: any(replied(sid) for sid in sessions() - previous))
            submitted, = [sid for sid in sessions() if 'homedraft' in page(sid)]
            assert submitted not in previous and replied(submitted) and not replied(third)
            records = api.call('session/page', request=dict(
                address=dict(kind='session', sessionId=submitted), maxMessages=10))['records']
            events = [r['event'] for r in records if r['type'] == 'event']
            start, = [e['seq'] for e in events if e['type'] == 'turn/start']
            permissions = [e['data']['preset'] for e in events
                           if e['type'] == 'permission/preset' and e['seq'] < start]
            assert permissions[-1] == 'read-only', permissions
            print('Home draft retried only after Enter, with read-only confirmed before the turn')

            # Keep composing while the first submission is still creating a
            # session. No control should offer changes to the frozen choices.
            click(104, 86)
            sleep(.6)
            previous = sessions()
            model.answer = 'first-create-reply'
            with hold_write(home, 'session/create', lambda: compose('firstline', y=423)):
                compose(['Home', *(['Delete'] * 9), *'nextdraft'], submit=False, y=423)

                def controls():
                    w.warp_pointer(580, 230)
                    display.sync()
                    sleep(.3)
                    return [w.get_image(300, y, 585, 38, X.ZPixmap, 0xffffffff).data
                            for y in (6, 350, 465)]

                locked = controls()
                for x, y in [(405, 483), (480, 370), (812, 483)]:
                    click(x, y)
                    assert controls() == locked, 'Opened an option during session creation'
                activate(third)
            wait_for(lambda: any(replied(sid) for sid in sessions() - previous))
            created, = sessions() - previous
            sleep(.7)
            activate(created)
            sleep(.7)
            assert 'firstline' in page(created) and 'nextdraft' not in page(created)
            click(403, 759)
            sleep(.4)
            click(370, 200)
            sleep(.8)
            model.answer = 'next-draft-reply'
            compose('')
            wait_for(lambda: replied(created))
            assert 'nextdraft' in page(created) and 'nextdraft' not in page(third)
            records = api.call('session/page', request=dict(
                address=dict(kind='session', sessionId=created), maxMessages=10))['records']
            permission = None
            turns = []
            for record in records:
                event = record.get('event', {})
                if event.get('type') == 'permission/preset':
                    permission = event['data']['preset']
                elif event.get('type') == 'turn/start':
                    turns.append(permission)
            assert turns == ['workspace-write', 'read-only'], turns
            print('First submission kept its options, next draft survived and used confirmed read-only')

            # If creation fails after the editor changes, neither text may be
            # delivered to Third. Both remain available on the home screen.
            click(104, 86)
            sleep(.6)
            compose('blankdraft', submit=False, y=423)
            click(403, 483)
            sleep(.4)
            click(370, 200)
            before = mux.stat().st_size
            with hold_write(home, 'permissionPresets/set', lambda: compose('', y=423)):
                compose(['Home', *(['Delete'] * 10), *'newdraft'], submit=False, y=423)
                activate(third)
            wait_for(lambda: mux.stat().st_size > before)
            sleep(.6)
            click(104, 86)
            sleep(.6)
            click(350, 289)  # Switch to the failed original.
            previous = sessions()
            assert all('blankdraft' not in page(sid) and 'newdraft' not in page(sid)
                       for sid in previous)
            model.answer = 'retried-original'
            compose('', y=438)
            wait_for(lambda: any(replied(sid) for sid in sessions() - previous))
            original, = [sid for sid in sessions() if 'blankdraft' in page(sid)]
            assert original not in previous and replied(original)
            records = api.call('session/page', request=dict(
                address=dict(kind='session', sessionId=original), maxMessages=10))['records']
            events = [r['event'] for r in records if r['type'] == 'event']
            start, = [e['seq'] for e in events if e['type'] == 'turn/start']
            assert [e['data']['preset'] for e in events
                    if e['type'] == 'permission/preset' and e['seq'] < start][-1] == 'read-only'
            sleep(.6)
            click(104, 86)
            sleep(.6)
            assert all('newdraft' not in page(sid) for sid in sessions())
            model.answer = 'next-edit-reply'
            compose('', y=423)
            wait_for(lambda: any(replied(sid) for sid in sessions()))
            other, = [sid for sid in sessions() if 'newdraft' in page(sid)]
            assert other != original and other not in previous and replied(other)
            assert 'blankdraft' not in page(third) and 'newdraft' not in page(third)
            print('Failed original and next edit survived the switch, each sent only on manual Enter')
        assert proc.returncode == 0
        assert replied(other), 'Desktop shutdown interrupted the external service'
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
