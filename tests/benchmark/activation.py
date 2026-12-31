"""Linux: exercise external window handoff, navigation and Harness home isolation."""
import argparse
from contextlib import contextmanager
import fcntl
import os
from pathlib import Path
import signal
import subprocess
import tempfile
from time import sleep

from Xlib import X, XK, protocol
from Xlib.ext import xtest
from compare import APP, DSH, screen, server
from recovery import hosts, wait_for


def visible(display):
    return {w.id: w for w in display.screen().root.query_tree().children
            if w.get_attributes().map_state == X.IsViewable and w.get_geometry().width > 600}


def close(display, window, proc):
    window.send_event(protocol.event.ClientMessage(
        window=window, client_type=display.intern_atom('WM_PROTOCOLS'),
        data=(32, [display.intern_atom('WM_DELETE_WINDOW'), X.CurrentTime, 0, 0, 0])))
    display.sync()
    assert proc.wait(timeout=12) == 0


def owner_released(home):
    with (home/'desktop-gpui/profile-web/owner.lock').open('r+') as lease:
        try:
            fcntl.flock(lease, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return True
        except BlockingIOError:
            return False


@contextmanager
def paused(proc):
    proc.send_signal(signal.SIGSTOP)
    try:
        assert os.WIFSTOPPED(os.waitpid(proc.pid, os.WUNTRACED)[1])
        yield
    finally:
        proc.send_signal(signal.SIGCONT)


def click(display, w, x, y, button=1):
    w.warp_pointer(x, y)
    for event in (X.ButtonPress, X.ButtonRelease):
        xtest.fake_input(display, event, button)
    display.sync()
    sleep(.2)


def type_keys(display, names):
    for name in names:
        code = display.keysym_to_keycode(XK.string_to_keysym(name))
        for event in (X.KeyPress, X.KeyRelease):
            xtest.fake_input(display, event, code)
        display.sync()
        sleep(.06)


def check_history(display, w, home, forward, source, history):
    pages, mux = home/'count-page', home/'count-mux'
    drop, handshake, page = home/'drop-mux', home/'hold-mux', home/'hold-page'
    pages.touch()

    def older():
        count = pages.stat().st_size
        click(display, w, 741, 23)
        wait_for(lambda: pages.stat().st_size == count + 1)
        sleep(.3)

    def full_trace():
        older()
        older()
        click(display, w, 378, 58)
        # Compare every viewport, including the join between pages and the
        # final row number, against uninterrupted pagination of the same data.
        frames = []
        for _ in range(60):
            frame = hash(w.get_image(302, 78, 540, 715, X.ZPixmap, 0xffffffff).data)
            if frames and frames[-1] == frame:
                assert len(frames) > 3
                return frames
            frames.append(frame)
            click(display, w, 600, 310, button=5)
        raise AssertionError('Trace did not reach the last row')

    forward(DSH_SESSION=history)
    expected = full_trace()
    for first, second in [(handshake, page), (page, handshake)]:
        forward(DSH_SESSION=source)
        connections = mux.stat().st_size
        drop.touch()
        forward(DSH_SESSION=history)
        older()
        page.touch()
        try:
            older()  # Outstanding page from the old subscription.
            count = pages.stat().st_size
            drop.unlink()
            sleep(.6)
            handshake.touch()
            forward(DSH_SESSION=history)
            assert mux.stat().st_size == connections + 2
            click(display, w, 741, 23)  # Old cursor must not be usable now.
            first.unlink()
            sleep(.8)
            second.unlink()
            sleep(.8)
            assert pages.stat().st_size == count, 'Paged before the new snapshot'
            assert full_trace() == expected, 'History changed across resubscription'
        finally:
            for path in (drop, handshake, page):
                path.unlink(missing_ok=True)
    print('35 turns matched the uninterrupted trace in both page/snapshot orders')


def check(app, home, env, display):
    @contextmanager
    def launch(*, forwarded=False, **options):
        prior = visible(display)
        with subprocess.Popen([app], cwd=home, env=dict(env, **options)) as proc:
            w = None
            try:
                def new_window():
                    return next((win for key, win in visible(display).items() if key not in prior), None)

                wait_for(lambda: proc.poll() is not None or new_window())
                w = new_window()
                if forwarded:
                    assert w is None and proc.returncode == 0, 'Expected a successful forward'
                    assert visible(display).keys() == prior.keys()
                    yield
                    return
                assert w is not None, 'Expected a new desktop'
                w.configure(x=0, y=0, width=920, height=800)
                w.set_input_focus(X.RevertToPointerRoot, X.CurrentTime)
                display.sync()
                yield w, proc
            finally:
                if proc.poll() is None:
                    if w is not None:
                        close(display, w, proc)
                    else:
                        proc.terminate()

    def forward(**options):
        with launch(forwarded=True, **options):
            sleep(.6)

    retry = home/'retry'
    missing = retry/'runtime'
    with launch(DSH_HOME=str(retry), DSH_RUNTIME=str(missing)) as (failed, old):
        wait_for(lambda: owner_released(retry))
        assert not hosts(old, app) and not (retry/'profiles').exists()
        with launch(DSH_HOME=str(retry)) as (_, new):
            wait_for((retry/'profiles/web/package.json').is_file)
            forward(DSH_HOME=str(retry))
            # Repair the old window's runtime and retry while the new owner is live.
            missing.symlink_to(app.parent/'runtime', target_is_directory=True)
            failed.configure(stack_mode=X.Above)
            failed.set_input_focus(X.RevertToPointerRoot, X.CurrentTime)
            display.sync()
            click(display, failed, 600, 62)
            sleep(1)
            assert not hosts(old, app) and len(hosts(new, app)) == 1
        click(display, failed, 600, 62)
        wait_for(lambda: hosts(old, app))
        forward(DSH_HOME=str(retry))
        assert len(hosts(old, app)) == 1 and len(visible(display)) == 1
    print('Failed startup yielded to a new owner, then reclaimed only after its exit')

    # The profile and locks must both use the lexical parent of the symlink.
    a, b = home/'a', home/'b'
    a.mkdir()
    (b/'sub').mkdir(parents=True)
    (a/'current').symlink_to(b/'sub', target_is_directory=True)
    with launch(DSH_HOME='a/current/../dsh') as (_, first):
        wait_for((a/'dsh/profiles/web/package.json').is_file)
        assert (a/'dsh/desktop-gpui/profile-web/owner.lock').exists() and not (b/'dsh').exists()
        initial = hosts(first, app)
        assert len(initial) == 1
        forward(DSH_HOME=str(a/'dsh'))
        with launch(DSH_HOME=str(b/'dsh')) as (_, second):
            wait_for((b/'dsh/profiles/web/package.json').is_file)
            assert hosts(first, app) == initial and len(hosts(second, app)) == 1
            assert len(visible(display)) == 2
    print('Lexical home reused its Host and the other home started independently')

    mux = home/'count-mux'
    mux.touch()
    hook = Path(__file__).resolve().with_name('hold_rpc.cjs').as_uri()
    with server(home, dict(env, NODE_OPTIONS='--import=' + hook)) as (api, model):
        source = api.create(model, home, 6, 'Source')
        target = api.create(model, home, 1, 'Target')
        history = api.create(model, home, 35, 'History')
        attach = dict(DSH_WEB_URL=api.url, DSH_SESSION=source)

        def page(sid):
            # GUI interactions can outlast the Host's HTTP keep-alive timeout.
            api.http.close()
            return str(api.call('session/page', request=dict(
                address=dict(kind='session', sessionId=sid), maxMessages=6)))

        def submit(w, text, reply, sid):
            model.answer = reply
            click(display, w, 560, 710)
            type_keys(display, [*text, 'Return'])
            wait_for(lambda: reply in page(sid))
            assert reply not in page(source if sid == target else target)

        with launch(**attach) as (w, first):
            wait_for(lambda: mux.stat().st_size >= 2)
            sleep(1)
            click(display, w, 560, 710)
            type_keys(display, 'navdraft')

            def body():
                return w.get_image(335, 145, 360, 420, X.ZPixmap, 0xffffffff).data

            bottom = body()
            for _ in range(3):
                click(display, w, 600, 310, button=4)
            sleep(.5)
            scrolled = body()
            assert scrolled != bottom, 'Scroll did not move'
            connections = mux.stat().st_size
            click(display, w, 85, 138)  # Plugins
            sleep(.8)
            plugins = body()
            assert plugins != scrolled
            forward()
            assert body() == plugins, 'Plain activation changed the page'
            forward(DSH_SESSION=source)
            assert body() == scrolled, 'Explicit activation did not restore the same view'
            assert mux.stat().st_size == connections, 'Session was resubscribed'
            submit(w, '', 'draft-sent', source)
            assert 'navdraft' in page(source)
            print('Same session restored chat, scroll position, subscription and draft')

            # Disconnect only the next follow, after a draft has been entered.
            drop, hold = home/'drop-mux', home/'hold-mux'
            drop.touch()
            forward(DSH_SESSION=target)
            wait_for(lambda: mux.stat().st_size == connections + 1)
            sleep(.8)
            click(display, w, 560, 710)
            type_keys(display, 'retrydraft')
            drop.unlink()
            sleep(.6)
            click(display, w, 85, 138)
            hold.touch()
            try:
                forward(DSH_SESSION=target)
                wait_for(lambda: mux.stat().st_size == connections + 2)
                forward(DSH_SESSION=target)  # Same ID while the handshake is pending.
                assert mux.stat().st_size == connections + 2
            finally:
                hold.unlink()
            sleep(1)
            assert 'retrydraft' not in page(target), 'Resubscription sent the draft'
            submit(w, '', 'retry-reply', target)
            assert 'retrydraft' in page(target) and 'retrydraft' not in page(source)
            assert mux.stat().st_size == connections + 2
            print('Interrupted subscription retried once, draft sent explicitly to Target')

            check_history(display, w, home, forward, source, history)

            with launch(**attach) as (other, second):
                sleep(2)
                submit(other, 'attached', 'attached-reply', source)
                close(display, w, first)
                forward(DSH_SESSION=target)
                assert not hosts(second, app) and len(visible(display)) == 1
                submit(other, 'handoff', 'handoff-reply', target)
                print('Surviving external window received the launch without starting a Host')

        for failure, options in [('login', dict(DSH_WEB_URL=api.url.split('?')[0])),
                                 ('startup', dict(DSH_BIN=str(home/'missing-dsh')))]:
            with launch(**options) as (_, invalid):
                with launch(**attach) as (valid, second):
                    sleep(2)
                    submit(valid, 'connected', failure + '-valid', source)
                    forward(DSH_SESSION=target)
                    assert not hosts(invalid, app) and not hosts(second, app)
                    submit(valid, 'again', failure + '-corrected', target)
                    print('Failed', failure, 'did not capture the launch for the valid window')
            assert failure + '-corrected' in page(target)
        # Let the sender observe the receipt only after the receiver has
        # closed and the profile is available to a new bundled instance.
        opened = home/'opened'
        opener = home/'xdg-open'
        opener.write_text('#!/bin/sh\necho opened >> "$HOME/opened"\n')
        opener.chmod(0o700)
        options = dict(PATH=str(home), DBUS_SESSION_BUS_ADDRESS='unix:path=' + str(home/'no-bus'))
        coord = home/'desktop-gpui/profile-web'
        with launch(**attach, **options) as (w, receiver):
            forward()
            with paused(receiver):
                sender = subprocess.Popen([app, '--web'], cwd=home, env=dict(env, **options))
                try:
                    wait_for(lambda: list(coord.glob('*.pending')))
                    with paused(sender):
                        receiver.send_signal(signal.SIGCONT)
                        wait_for(lambda: list(coord.glob('*.accepted')) and opened.exists())
                        close(display, w, receiver)
                        assert owner_released(home)
                    assert sender.wait(timeout=5) == 0
                    assert opened.read_text().splitlines() == ['opened']
                    assert not visible(display) and not list(coord.glob('activate-*'))
                finally:
                    if sender.poll() is None:
                        sender.kill()
                        sender.wait(timeout=5)
        assert 'startup-corrected' in page(target)
        print('Accepted web request opened once across receiver shutdown, external Host survived')
        api.http.close()
        assert all(p.stat().st_size == 0 for p in (home/'desktop-gpui').rglob('*') if p.is_file())


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('--native', type=Path, default=APP)
    args = parser.parse_args()
    if not DSH:
        parser.error('The system dsh command is required for this test')
    with tempfile.TemporaryDirectory() as directory:
        env = dict(os.environ, HOME=directory, DSH_HOME=directory, DSH_PROFILE='web',
                   MOCK_DSH_KEY='test', DSH_TELEMETRY_DISABLED='1')
        for name in ('DSH_BIN', 'DSH_RUNTIME', 'DSH_WEB_URL', 'DSH_SESSION', 'NODE_OPTIONS',
                     'NODE_PATH', 'DEEPSEEK_API_KEY', 'OPENAI_API_KEY', 'ANTHROPIC_API_KEY'):
            env.pop(name, None)
        with screen(Path(directory), env) as display:
            check(args.native.resolve(), Path(directory), env, display)
