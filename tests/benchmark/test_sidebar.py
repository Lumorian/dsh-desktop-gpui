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

from PIL import Image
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
                    self.wait_for(self.initial_rows_visible, 'Initial session rows did not appear')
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

    def wait_for(self, ready, message):
        deadline = monotonic() + 5
        while not ready():
            if monotonic() > deadline:
                self.fail(message)
            sleep(.05)

    def wait_for_rows(self, expected):
        self.wait_for(lambda: self.rows() == expected, 'Unfiltered rows not restored')

    def text_mask(self, top, height):
        size = (130, height)
        raw = self.w.get_image(40, top, *size, X.ZPixmap, 0xffffffff)
        pixels = Image.frombytes('RGB', size, raw.data, 'raw', 'BGRX')
        return pixels.convert('L').point(lambda x: 255 if x < 205 else 0)

    def initial_rows_visible(self):
        # Xvfb may map a black window before GPUI paints its first frame.
        # Require distinct text surrounded by padding on all three 34 px rows.
        pixels = self.text_mask(304, 96)
        rows = set()
        for y in (0, 34, 68):
            row = pixels.crop((0, y, pixels.width, y + 28))
            bounds = row.getbbox()
            if not bounds or bounds[1] == 0 or bounds[3] == row.height:
                return False
            rows.add(row.tobytes())
        return len(rows) == 3

    def wait_for_hit(self, alpha, snippet):
        # Search rows are 50 px tall. The status bar above them changes height
        # when paging becomes available. Compare glyphs from this same window
        # so this doesn't depend on a particular system font or a golden image.
        deadline = monotonic() + 5
        while monotonic() < deadline:
            pixels = self.text_mask(370, 170)
            bounds = pixels.getbbox()
            if bounds:
                y = bounds[1]
                title = pixels.crop((0, y, 130, y + alpha.height))

                def excerpt(index):
                    top = y + 18 + 50 * index
                    return pixels.crop((0, top, 130, top + 19))

                initial, updated = excerpt(1), excerpt(2)
                expected = {'abc initial':initial, 'abc updated':updated}[snippet]
                if (title == alpha and initial.getbbox() and updated.getbbox()
                        and initial != updated and excerpt(0) == expected):
                    return
            sleep(.05)
        self.fail(f'Alpha and its "{snippet}" snippet did not appear before refresh')

    def wait_for_query(self, target):
        # Reopening can start a real prefix search if typing exceeds debounce.
        for _ in target['query']:
            request = self.receive()
            if request == target:
                return
            self.assertIn(request, [dict(target, query=q) for q in ('a', 'ab')])
        self.fail(f'Search did not reach {target}')

    def test_input_retry_paging_and_close(self):
        with self.desktop('search'):
            closed = self.rows()
            alpha = self.text_mask(304, 28)
            bounds = alpha.getbbox()
            self.assertIsNotNone(bounds)
            alpha = alpha.crop((0, bounds[1], 130, bounds[3]))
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
            self.wait_for_hit(alpha, 'abc initial')
            self.click(222, 315)  # Attempt to page during indexing.
            self.assertEqual(self.receive(), dict(first, continuation=True))
            self.send('updated')
            self.wait_for_hit(alpha, 'abc updated')
            self.send('refresh')  # Identical catalog must preserve the page.
            self.assertEqual(self.receive(), 'refreshed')
            self.wait_for_hit(alpha, 'abc updated')
            self.click(222, 315)
            self.assertEqual(self.receive(), dict(first, continuation=True, expanded=True, seen=['1']))
            self.click(192, 250)
            self.assertEqual(self.receive(), 'stream cancelled')
            self.wait_for_rows(closed)
            self.click(192, 250)
            self.wait_for_rows(opened)
            self.type_key('a')
            sleep(.35)  # Deliberately exercise a debounced prefix.
            for key in 'bc':
                self.type_key(key)
            self.wait_for_query(first)
            for change in ('rename', 'archive', 'restore'):
                self.send('updated')
                sleep(.2)
                self.send(change)
                self.assertEqual(self.receive(), first)

    def edit_button_visible(self):
        # The dark gear disappears during saves and resync. Ignore the
        # workspace row's lighter hover background and muted status text.
        data = self.w.get_image(778, 338, 20, 17, X.ZPixmap, 0xffffffff).data
        return sum(value < 90 for value in data[2::4]) > 20

    def save_button_visible(self):
        # Blue button in the editor, including its darker hover state.
        blue, _, red, _ = self.w.get_image(802, 587, 1, 1, X.ZPixmap, 0xffffffff).data
        return blue > red + 80

    def open_directories(self):
        self.click(450, 368)
        self.reopen_directories()

    def reopen_directories(self):
        self.wait_for(self.edit_button_visible, 'Edit button not restored')
        self.click(810, 346)
        self.wait_for(self.save_button_visible, 'Directory editor did not open')

    def change_workspace(self, change):
        self.send(change)
        self.assertEqual(self.receive(), 'applied')

    def test_directory_conflicts(self):
        for change in ('remove', 'rollback', 'equal', 'offline', 'disconnect'):
            with self.subTest(change=change), self.desktop('queue'):
                self.open_directories()
                self.click(711, 389)  # Promote B
                self.click(816, 595)  # Queue [B,A,C] behind initializeDefault.
                self.wait_for(lambda: not self.save_button_visible(), 'Save was not queued')
                self.change_workspace(change)
                self.send('release')
                self.wait_for(lambda: self.w.get_image(670, 244, 1, 1, X.ZPixmap, 0xffffffff)
                              .data[:3] == bytes.fromhex('eeeeff'), 'Expected a conflict banner')
                if change == 'offline':
                    self.change_workspace('resume')
                self.click(746, 595)  # Cancel the stale draft.
                self.reopen_directories()
                if change in ('offline', 'disconnect'):
                    self.click(814, 440)  # Recovered the same baseline. Remove C.
                    expected = ['/A', '/B']
                else:
                    self.click(711, 389)  # Promote B on the new [A,B] baseline.
                    expected = ['/B', '/A']
                self.click(816, 595)
                # No stale request may precede this fresh write in the FIFO.
                self.assertEqual(self.receive(), expected)

    def test_saved_directories_before_follow_echo(self):
        for change in ('receipt', 'replace', 'previous', 'disconnect'):
            delayed = change in ('previous', 'disconnect')
            with self.subTest(change=change), self.desktop('inflight' if delayed else 'receipt'):
                self.open_directories()
                self.click(814, 440)  # Remove C.
                self.click(816, 595)
                self.assertEqual(self.receive(), ['/A', '/B'])
                if delayed:
                    self.change_workspace(change)
                    self.send('ack')
                if change == 'replace':
                    self.wait_for(self.edit_button_visible, 'Save not confirmed')
                    self.send('replace')  # A delayed pre-commit snapshot.
                if change != 'receipt':
                    self.assertEqual(self.receive(), 'snapshot')
                self.reopen_directories()
                self.click(711, 389)
                self.click(816, 595)
                self.assertEqual(self.receive(), ['/B', '/A'])

    def test_later_removal_before_receipt(self):
        with self.desktop('later'):
            self.open_directories()
            self.click(711, 389)
            self.click(816, 595)
            self.assertEqual(self.receive(), ['/B', '/A', '/C'])
            self.change_workspace('rollback')  # Later [A,B], earlier wall time.
            self.send('ack')
            self.assertEqual(self.receive(), 'snapshot')
            self.reopen_directories()
            self.click(711, 389)
            self.click(816, 595)
            self.assertEqual(self.receive(), ['/B', '/A'])


if __name__ == '__main__':
    unittest.main()
