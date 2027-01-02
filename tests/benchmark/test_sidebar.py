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
                env['DSH_WEB_URL'] = 'http://127.0.0.1:{port}/?token={token}'.format(**self.receive())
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
        # Exclude the blinking caret, buttons and running status dot.
        return self.w.get_image(12, 303, 225, 180, X.ZPixmap, 0xffffffff).data

    def wait_for(self, ready, message, timeout=5):
        deadline = monotonic() + timeout
        while not ready():
            if monotonic() > deadline:
                self.fail(message)
            sleep(.05)

    def wait_for_rows(self, expected):
        self.wait_for(lambda: self.rows() == expected, 'Unfiltered rows not restored')

    def open_search(self):
        closed = self.rows()
        self.click(192, 250)
        self.wait_for(lambda: self.rows() != closed, 'Search box did not expand')
        return self.rows()

    def text_mask(self, top, height, left=40):
        size = (130, height)
        raw = self.w.get_image(left, top, *size, X.ZPixmap, 0xffffffff)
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
            opened = self.open_search()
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
            # Wait for Alpha's new running dot. An unchanged title catalog
            # must preserve paging after Desktop consumes the refresh.
            self.send('refresh')
            self.wait_for(lambda: self.blue_at(255, 406), 'Catalog refresh did not render')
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
            for change in ('rename', 'archive'):
                self.send('updated')
                self.wait_for_hit(alpha, 'abc updated')
                self.send(change)
                self.assertEqual(self.receive(), first)
            # Unarchive while the preceding search is still in flight.
            self.send('restore')
            self.assertEqual(self.receive(), first)

    def banner_height(self):
        # A one- or two-line error banner moves the workspace controls down.
        data = self.w.get_image(354, 224, 1, 64, X.ZPixmap, 0xffffffff).data
        return data.count(bytes.fromhex('eeeeff'))

    def edit_button_visible(self):
        # The dark gear disappears during saves and resync. Ignore the
        # workspace row's lighter hover background and muted status text.
        data = self.w.get_image(778, 338 + self.banner_height(), 20, 17, X.ZPixmap, 0xffffffff).data
        return sum(value < 90 for value in data[2::4]) > 20

    def blue_at(self, x, y):
        blue, _, red, _ = self.w.get_image(x, y, 1, 1, X.ZPixmap, 0xffffffff).data
        return blue > red + 80

    def save_button_visible(self):
        return self.blue_at(802, 587)

    def open_directories(self):
        self.click(450, 368)
        self.reopen_directories()

    def reopen_directories(self):
        self.wait_for(self.edit_button_visible, 'Edit button not restored')
        self.click(810, 346 + self.banner_height())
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
                self.wait_for(self.banner_height, 'Expected a conflict banner')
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

    def remove_c(self):
        self.open_directories()
        self.click(814, 440)
        self.click(816, 595)
        self.assertEqual(self.receive(), ['/A', '/B'])

    def promote_b(self):
        self.reopen_directories()
        self.click(711, 389)
        self.click(816, 595)
        self.assertEqual(self.receive(), ['/B', '/A'])

    def wait_for_snapshot(self):
        self.assertEqual(self.receive(), 'snapshot')
        # Keep the response gated until the stale button disappears, even
        # when the server received the request before the next UI frame.
        self.wait_for(lambda: not self.edit_button_visible(), 'Editing enabled during confirmation')

    def delayed_replace(self):
        self.wait_for(self.edit_button_visible, 'Save not confirmed')
        self.send('replace')
        self.wait_for_snapshot()

    def test_saved_directories_before_follow_echo(self):
        for change in ('receipt', 'replace', 'previous', 'disconnect', 'lost'):
            delayed = change in ('previous', 'disconnect')
            with self.subTest(change=change), self.desktop('inflight' if delayed else change):
                self.remove_c()
                if delayed:
                    self.change_workspace(change)
                    self.send('ack')
                if change == 'lost':
                    self.wait_for(self.banner_height, 'No warning after losing the save receipt')
                if change == 'replace':
                    self.delayed_replace()
                elif change != 'receipt':
                    self.wait_for_snapshot()
                if change != 'receipt':
                    self.send('confirm')
                self.promote_b()

    def test_later_removal_before_receipt(self):
        with self.desktop('later'):
            self.open_directories()
            self.click(711, 389)
            self.click(816, 595)
            self.assertEqual(self.receive(), ['/B', '/A', '/C'])
            self.change_workspace('rollback')  # Later [A,B], earlier wall time.
            self.send('ack')
            self.wait_for_snapshot()
            self.send('confirm')
            self.promote_b()

    def test_explicit_rejection_keeps_the_draft(self):
        with self.desktop('reject'):
            self.remove_c()
            self.wait_for(self.banner_height, 'Missing rejection message')
            self.assertTrue(self.save_button_visible())
            self.click(711, 389 + self.banner_height())  # Promote B without reopening.
            self.click(816, 595)
            self.assertEqual(self.receive(), ['/B', '/A'])  # No snapshot needed.
            self.wait_for(self.edit_button_visible, 'Corrected edit was not saved')

    def test_refresh_replaces_pending_snapshot_and_retries_failure(self):
        with self.desktop('receipt'):
            self.remove_c()
            self.delayed_replace()
            self.click(681, 239)
            self.wait_for_snapshot()
            self.send('invalid')
            self.wait_for(self.banner_height, 'Failed snapshot did not offer retry')
            self.assertFalse(self.edit_button_visible())
            self.click(681, 239 + self.banner_height())
            self.wait_for_snapshot()
            self.wait_for(lambda: not self.banner_height(), 'Retry did not clear the failure banner')
            self.send('confirm')
            self.promote_b()

    def test_snapshot_deadline_survives_heartbeats_and_reconnect_clears_failure(self):
        with self.desktop('heartbeat'):
            self.remove_c()
            self.delayed_replace()
            self.assertEqual(self.receive(), 'pong')
            self.wait_for(self.banner_height, 'Heartbeats prevented the 15 s timeout', timeout=21)
            self.assertFalse(self.edit_button_visible())
            self.change_workspace('disconnect')  # Fresh baseline replaces the failed check.
            self.wait_for(lambda: not self.banner_height(), 'Stale error survived reconnect')
            self.promote_b()

    def test_stale_snapshot_retries_and_refilters_directory_hits(self):
        with self.desktop('receipt'):
            opened = self.open_search()
            self.type_key('z')
            self.assertEqual(self.receive(), {'query':'z', 'archived':'exclude'})
            self.wait_for(lambda: not self.text_mask(350, 96).getbbox(), 'Expected no Z matches')
            self.remove_c()
            self.delayed_replace()
            self.change_workspace('concurrent')
            self.send('confirm')  # Obsolete snapshot without /Z.
            self.wait_for_snapshot()
            self.send('confirm')  # Only the retry knows about /Z.
            self.wait_for(self.edit_button_visible, 'Retry failed to restore editing')
            self.click(840, 194)
            self.wait_for_rows(opened)

    def test_missing_environment_ignores_late_frames(self):
        with self.desktop('receipt'):
            self.remove_c()
            self.delayed_replace()
            title = self.text_mask(327, 20, 380)
            self.send('missing')
            self.wait_for(lambda: not self.text_mask(349, 20, 380).getbbox(), 'Stale paths retained')
            self.assertFalse(self.edit_button_visible())
            self.change_workspace('late')
            self.wait_for(lambda: self.text_mask(327, 20, 380) != title, 'Late upsert not rendered')
            self.assertFalse(self.edit_button_visible())
            self.change_workspace('delete')
            self.wait_for(lambda: not self.text_mask(327, 20, 410).getbbox(), 'Workspace not removed')
            self.assertFalse(self.edit_button_visible())

    def test_interrupted_workspace_stream_preserves_confirmed_display(self):
        with self.desktop('receipt'):
            self.remove_c()
            self.wait_for(self.edit_button_visible, 'Save not confirmed')
            confirmed = self.text_mask(349, 20, 380)
            self.assertIsNotNone(confirmed.getbbox())
            self.change_workspace('offline')
            self.wait_for(lambda: not self.edit_button_visible(), 'Editing enabled while offline')
            self.assertEqual(self.text_mask(349, 20, 380), confirmed)
            self.change_workspace('resume')
            self.promote_b()

    def test_main_disconnect_during_save(self):
        with self.desktop('inflight'):
            self.remove_c()
            self.send('drop')
            self.wait_for(self.banner_height, 'Main disconnect did not show an error')
            self.click(840, 194)  # Close the workspace modal to reconnect.
            self.wait_for(lambda: not self.banner_height(), 'Workspace modal did not close')
            self.click(740, 61)
            self.assertEqual(self.receive(), 'ready')
            self.remove_c()  # Fresh baseline, no stranded save blocking edits.


if __name__ == '__main__':
    unittest.main()
