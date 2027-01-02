"""Drive the real Linux GPUI sidebar and directory editor on a private Xvfb."""
from contextlib import contextmanager
import json
import os
from pathlib import Path
import queue
import subprocess
import tempfile
import threading
from time import monotonic, sleep
import unittest

from Xlib import X, XK
from Xlib.ext import xtest

from compare import ROOT, screen, window

BUILD = ROOT / 'target/release'


@contextmanager
def process(*args, **kwargs):
    with subprocess.Popen(args, **kwargs) as child:
        try:
            yield child
        finally:
            child.terminate()
            try:
                child.wait(timeout=3)
            except subprocess.TimeoutExpired:
                child.kill()


class SidebarTests(unittest.TestCase):
    @contextmanager
    def desktop(self, scenario):
        with tempfile.TemporaryDirectory() as temp:
            env = dict(HOME=temp, DSH_HOME=temp, XDG_RUNTIME_DIR=temp,
                       LANG='en_US.UTF-8', PATH=os.environ['PATH'])
            with screen(Path(temp), env, browser=True) as display, process(
                BUILD / 'runtime/bin/node', Path(__file__).with_name('sidebar.cjs'), scenario,
                env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
            ) as host:
                self.display = display
                self.commands = host.stdin
                self.messages = queue.Queue()

                def read():
                    for line in host.stdout:
                        self.messages.put(json.loads(line))

                threading.Thread(target=read, daemon=True).start()
                port = self.receive()
                env['DSH_WEB_URL'] = f'http://127.0.0.1:{port}/?token=local'
                with process(BUILD / 'dsh-desktop-gpui', env=env, cwd=temp) as app:
                    self.w = window(display)
                    self.w.configure(x=0, y=0, width=1200, height=800)
                    display.sync()
                    expected = ['ready', 'blocked'] if scenario == 'queue' else ['ready']
                    self.assertCountEqual([self.receive() for _ in expected], expected)
                    sleep(.5)
                    yield
                    self.assertIsNone(app.poll())

    def receive(self):
        return self.messages.get(timeout=6)

    def send(self, command):
        print(command, file=self.commands, flush=True)

    def click(self, x, y):
        self.w.warp_pointer(x, y)
        self.display.sync()
        sleep(.05)
        for event in (X.ButtonPress, X.ButtonRelease):
            xtest.fake_input(self.display, event, 1)
        self.display.sync()
        sleep(.2)

    def type_key(self, key):
        code = self.display.keysym_to_keycode(XK.string_to_keysym(key))
        for event in (X.KeyPress, X.KeyRelease):
            xtest.fake_input(self.display, event, code)
        self.display.sync()

    def rows(self):
        # Same window, same list area. Exclude the blinking caret and buttons.
        return self.w.get_image(12, 303, 250, 180, X.ZPixmap, 0xffffffff).data

    def wait_for_rows(self, expected):
        deadline = monotonic() + 3
        while self.rows() != expected:
            if monotonic() > deadline:
                self.fail('Sidebar did not restore the unfiltered session rows')
            sleep(.05)

    def test_input_retry_paging_and_close(self):
        with self.desktop('search'):
            closed = self.rows()
            self.click(192, 250)
            opened = self.rows()
            self.type_key('a')
            self.assertEqual(self.receive(), 'login')
            self.type_key('b')
            # The first HTTP login never replies. Both it and the following
            # open WebSocket must be closed by subsequent input.
            self.assertEqual(self.receive(), 'login cancelled')
            self.assertEqual(self.receive()['query'], 'ab')
            self.type_key('c')
            self.assertEqual(self.receive(), 'stream cancelled')
            first = self.receive()
            self.assertEqual(first, {'query':'abc', 'archived':'exclude'})
            self.send('initial')
            sleep(.3)
            self.assertNotEqual(self.rows(), opened)
            self.click(222, 315)  # Attempt to page during indexing.
            self.assertEqual(self.receive(), dict(first, continuation=True))
            self.send('updated')
            self.send('refresh')  # Identical catalog must preserve the page.
            sleep(.4)
            self.click(222, 315)
            self.assertEqual(self.receive(), dict(first, continuation=True, expanded=True, seen=['1']))
            self.click(192, 250)
            self.assertEqual(self.receive(), 'stream cancelled')
            self.wait_for_rows(closed)
            self.click(192, 250)
            self.wait_for_rows(opened)
            for key in 'abc':
                self.type_key(key)
            self.assertEqual(self.receive(), first)
            for change in ('rename', 'archive', 'restore'):
                self.send('updated')
                sleep(.2)
                self.send(change)
                self.assertEqual(self.receive(), first)

    def test_directory_writes(self):
        for queued in (True, False):
            with self.subTest(queued=queued), self.desktop('queue' if queued else 'receipt'):
                self.click(450, 368)  # Workspace menu
                self.click(810, 346)  # Edit directories
                self.click(711, 389)  # Promote B
                self.click(816, 595)  # Save
                if queued:
                    self.send('remove')
                    sleep(.3)
                    self.send('release')
                    sleep(.3)
                    self.click(746, 595)  # Cancel the stale draft after the conflict.
                else:
                    self.assertEqual(self.receive(), ['/B', '/A', '/C'])
                self.click(810, 346)
                if queued:
                    self.click(711, 389)  # Promote B on the new [A,B] baseline.
                else:
                    self.click(814, 440)  # Remove C before the first follow echo.
                self.click(816, 595)
                # This must be the next write, with no stale request preceding it.
                self.assertEqual(self.receive(), ['/B', '/A'])


if __name__ == '__main__':
    unittest.main()
