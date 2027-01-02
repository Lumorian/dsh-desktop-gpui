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
                    expected = ['ready']
                    if scenario == 'default-new':
                        expected.append('listed')
                    elif scenario == 'queue' or scenario.startswith('default'):
                        expected.append('blocked')
                    self.assertCountEqual([self.receive() for _ in expected], expected)
                    if scenario != 'default-new':
                        self.wait_for(self.initial_rows_visible, 'Initial session rows did not appear')
                    if scenario in ('default', 'default-delete') or scenario.startswith('cross'):
                        # Three sessions plus the ungrouped header can render
                        # before follow. A fifth row proves folders arrived too.
                        self.wait_for(lambda: self.text_mask(406, 28).getbbox(), 'Folders not rendered')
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

    def text_mask(self, top, height, left=40, threshold=205):
        size = (130, height)
        raw = self.w.get_image(left, top, *size, X.ZPixmap, 0xffffffff)
        pixels = Image.frombytes('RGB', size, raw.data, 'raw', 'BGRX')
        return pixels.convert('L').point(lambda x: 255 if x < threshold else 0)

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

    def edit_button_visible(self, row=0):
        # The dark gear disappears during saves and resync. Ignore the
        # workspace row's lighter hover background and muted status text.
        top = 338 + self.banner_height() + 54 * row
        data = self.w.get_image(778, top, 20, 17, X.ZPixmap, 0xffffffff).data
        return sum(value < 90 for value in data[2::4]) > 20

    def blue_at(self, x, y):
        blue, _, red, _ = self.w.get_image(x, y, 1, 1, X.ZPixmap, 0xffffffff).data
        return blue > red + 80

    def save_button_visible(self):
        return self.blue_at(802, 587)

    def open_directories(self):
        self.click(450, 368)
        self.reopen_directories()

    def reopen_directories(self, row=0):
        self.wait_for(lambda: self.edit_button_visible(row), 'Edit button not restored')
        self.click(810, 346 + self.banner_height() + 54 * row)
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
        for change in ('receipt', 'replace', 'previous', 'disconnect', 'lost', 'malformed'):
            delayed = change in ('previous', 'disconnect')
            with self.subTest(change=change), self.desktop('inflight' if delayed else change):
                self.remove_c()
                if delayed:
                    self.change_workspace(change)
                    self.send('ack')
                if change in ('lost', 'malformed'):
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

    def error_text(self):
        # Include the reason after the common RPC name, but not the clear button.
        if self.chat_error():
            return self.w.get_image(300, 65, 720, 34, X.ZPixmap, 0xffffffff).data

    def reject_after_close(self, row=0):
        previous = self.error_text()
        self.click(450, 403 if previous else 368)
        self.reopen_directories(row)
        self.click(814, 440)
        self.click(816, 595)
        self.assertEqual(self.receive(), ['/D', '/E'] if row else ['/A', '/B'])
        self.click(840, 194)
        self.wait_for_home()
        self.send('ack')
        self.wait_for(lambda: self.error_text() not in (None, previous), 'Late rejection not shown')
        return self.error_text()

    def retry_directories(self, row):
        self.reopen_directories(row)
        self.click(711, 389)
        self.click(816, 595)
        self.assertEqual(self.receive(), ['/E', '/D', '/F'] if row else ['/B', '/A', '/C'])
        self.wait_for(self.edit_button_visible, 'Retry not confirmed')

    def test_late_rejection_clears_only_after_retrying_the_same_workspace(self):
        with self.desktop('cross-late-reject'):
            first = self.reject_after_close()
            self.reject_after_close(1)
            self.click(450, 403)
            self.wait_for(self.banner_height, 'Rejection missing from workspace list')
            self.retry_directories(1)
            self.assertTrue(self.banner_height(), 'Retrying Y dismissed the error for X')
            self.click(840, 194)
            self.wait_for(lambda: self.error_text() == first, 'X error did not return after retrying Y')
            self.click(450, 403)
            self.retry_directories(0)
            self.assertFalse(self.banner_height(), 'Successful retry left a stale rejection')

    def test_dismiss_only_the_visible_rejection(self):
        with self.desktop('cross-late-reject'):
            first = self.reject_after_close()
            self.reject_after_close(1)
            self.click(1164, 82)
            self.wait_for(lambda: self.error_text() == first, 'Dismissed more than the Y rejection')
            self.click(1164, 82)
            self.wait_for(lambda: not self.chat_error(), 'Could not dismiss the X rejection')

    def test_chat_error_and_late_rejection_clear_independently(self):
        with self.desktop('cross-late-reject'):
            self.type_draft()
            rejection = self.reject_after_close()

            def fail_send():
                self.click(1070, 519)  # One-line banner above the composer.
                self.assertEqual(self.receive(), {'create':'w'})
                self.wait_for(lambda: self.error_text() not in (None, rejection), 'No chat error')
                return self.error_text()

            first = fail_send()
            self.click(1164, 82)
            self.wait_for(lambda: self.error_text() == rejection, 'Clearing chat also cleared X')
            fail_send()
            self.click(450, 403)
            self.retry_directories(0)
            self.click(840, 194)
            self.wait_for(lambda: self.error_text() == first, 'Retrying X also cleared chat')
            self.click(1164, 82)
            self.wait_for(lambda: not self.chat_error(), 'Retry failed to clear hidden X rejection')

    def test_failed_default_initialization_displays_error(self):
        with self.desktop('default-failure'):
            self.assertFalse(self.chat_error())
            self.send('release')
            self.wait_for(self.chat_error, 'Failed initialization did not show an error')
            self.click(1164, 82)
            self.wait_for(lambda: not self.chat_error(), 'Initialization error did not clear')

    def test_snapshot_precedes_the_first_workspace_update(self):
        with self.desktop('arrival'):
            self.remove_c()
            self.delayed_replace()
            self.send('confirm-new')  # Y now has [D,E], but follow still only knows X.
            self.wait_for(self.edit_button_visible, 'First confirmation did not settle')
            self.assertFalse(self.edit_button_visible(1))
            self.send('introduce-y')
            self.wait_for(lambda: self.text_mask(381, 20, 380).getbbox(), 'Y did not appear')
            self.assertTrue(self.edit_button_visible())
            self.assertFalse(self.edit_button_visible(1), 'Stale Y directories became editable')
            self.assertEqual(self.receive(), 'snapshot')
            self.send('confirm-new')
            self.reopen_directories(1)
            self.click(711, 389)
            self.click(816, 595)
            self.assertEqual(self.receive(), ['/E', '/D'])

    def test_refresh_replaces_pending_snapshot_and_retries_failure(self):
        with self.desktop('receipt'):
            self.remove_c()
            self.delayed_replace()
            self.click(681, 239)
            self.wait_for_snapshot()
            for failure in ('invalid', 'mismatch', 'empty'):
                self.send(failure)
                self.wait_for(self.banner_height, f'{failure} snapshot did not offer retry')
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
            self.wait_for(self.banner_height, 'Heartbeats prevented the 15 s timeout', timeout=21)
            # Start at login and allow for scheduling jitter, but reject
            # closing 11 s after the snapshot (13.6 s total) or restarting
            # the 15 s budget after login (17.6 s total).
            timing = self.receive()
            self.assertGreaterEqual(timing['closed'], 14250)
            self.assertLess(timing['closed'], 16500)
            # Require a Pong within two ping intervals of closure.
            self.assertLessEqual(timing['closed'] - timing['lastPong'], 2000)
            self.assertFalse(self.edit_button_visible())
            self.change_workspace('disconnect')  # Fresh baseline replaces the failed check.
            self.wait_for(lambda: not self.banner_height(), 'Stale error survived reconnect')
            self.promote_b()

    def search_for_z(self):
        opened = self.open_search()
        self.type_key('z')
        self.assertEqual(self.receive(), {'query':'z', 'archived':'exclude'})
        self.wait_for(lambda: not self.text_mask(350, 96).getbbox(), 'Expected no Z matches')
        return opened

    def confirm_with_z(self):
        # The dimmed sidebar behind the editor renders hits only once the UI
        # has applied X's snapshot containing /Z. The socket alone cannot tell.
        def hits():
            return self.text_mask(350, 96, threshold=120).getbbox()

        self.assertFalse(hits())
        self.send('confirm')
        self.wait_for(hits, 'Confirmation not reflected in the sidebar')

    def test_snapshot_invalidates_only_changed_workspace_drafts(self):
        for change in ('same-y', 'remove-f'):
            with self.subTest(change=change), self.desktop('cross'):
                self.search_for_z()
                self.remove_c()
                self.reopen_directories(1)
                self.click(711, 389)  # Promote E in Y while X awaits its echo.
                self.send(change)  # Old X echo. No Y follow frame is delivered.
                self.assertEqual(self.receive(), 'snapshot')
                self.confirm_with_z()
                self.click(816, 595)
                if change == 'remove-f':
                    self.wait_for(self.banner_height, 'Outdated Y draft was not rejected')
                    self.click(746, 595)
                    self.reopen_directories(1)
                    self.click(711, 389)
                    self.click(816, 595)
                    self.assertEqual(self.receive(), ['/E', '/D'])
                else:
                    self.assertEqual(self.receive(), ['/E', '/D', '/F'])

    def test_background_failure_and_retry_preserve_other_workspace_error(self):
        with self.desktop('cross-reject'):
            self.search_for_z()
            self.remove_c()
            self.delayed_replace()
            self.reopen_directories(1)
            self.click(711, 389)
            self.click(816, 595)
            self.assertEqual(self.receive(), ['/E', '/D', '/F'])
            self.wait_for(self.banner_height, 'Missing Y rejection message')
            rejection = self.text_mask(224, 38, 360)
            self.assertIsNotNone(rejection.getbbox())
            self.send('invalid')  # X fails while Y's editor is still open.
            self.assertEqual(self.receive(), 'snapshot closed')
            self.send('rename')  # Round trip through the UI after the failure.
            self.assertEqual(self.receive(), {'query':'z', 'archived':'exclude'})
            self.assertEqual(self.text_mask(224, 38, 360), rejection)
            self.send('same-y')  # X's next follow frame triggers another read.
            self.assertEqual(self.receive(), 'snapshot')
            self.confirm_with_z()
            self.assertTrue(self.save_button_visible())
            self.assertEqual(self.text_mask(224, 38, 360), rejection)

    def test_stale_snapshot_retries_and_refilters_directory_hits(self):
        with self.desktop('receipt'):
            opened = self.search_for_z()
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

    def wait_for_home(self):
        self.wait_for(lambda: not self.text_mask(185, 20, 340).getbbox(), 'Workspace dialog still open')

    def chat_error(self):
        pixel = self.w.get_image(297, 80, 1, 1, X.ZPixmap, 0xffffffff).data
        return pixel[:3] == bytes.fromhex('eeeeff')

    def type_draft(self):
        self.wait_for_home()
        self.click(506, 423)
        for key in 'demo':
            self.type_key(key)
        self.wait_for(lambda: self.blue_at(1064, 476), 'Send button did not activate')

    def send_draft(self, target):
        self.wait_for_home()
        self.wait_for(lambda: self.blue_at(1064, 476), 'Lost draft')
        self.click(1070, 484)
        self.assertEqual(self.receive(), {'create':target})
        self.assertEqual(self.receive(), {'sessionId':'created', 'content':[{'type':'text', 'text':'demo'}]})

    def test_missing_workspace_cannot_create_or_redirect_a_session(self):
        with self.desktop('cross'):
            self.remove_c()
            self.delayed_replace()
            self.send('missing-x')
            self.wait_for(lambda: not self.text_mask(349, 20, 380).getbbox(), 'Stale paths retained')
            self.click(840, 194)
            self.type_draft()
            self.click(1070, 484)

            self.wait_for(self.chat_error, 'No prompt to reselect the missing workspace')
            self.change_workspace('late')  # No session/create before an explicit selection.
            self.click(1164, 82)
            self.wait_for(lambda: not self.chat_error(), 'Chat error was not dismissed')
            self.click(450, 368)
            self.wait_for(lambda: self.edit_button_visible(1), 'Workspace list did not open')
            self.click(450, 346)  # Clicking missing X must keep the selector open.
            self.wait_for(self.banner_height, 'Missing workspace was selectable')
            self.click(450, 400 + self.banner_height())  # Choose Y explicitly.
            self.wait_for_home()
            self.wait_for(lambda: self.blue_at(1064, 476), 'Draft missing after reselection')
            self.click(64, 284)  # The stale X folder is still in the sidebar.
            self.wait_for(self.chat_error, 'Missing workspace selectable from sidebar')
            self.click(1164, 82)
            self.wait_for(lambda: not self.chat_error(), 'Chat error was not dismissed')
            self.send_draft('y')

    def test_missing_workspace_blocks_creation_during_recheck(self):
        for change in ('missing-y', 'changed-y'):
            with self.subTest(change=change), self.desktop('cross'):
                self.click(64, 419)  # Select Y, below X's three sessions.
                self.remove_c()
                self.delayed_replace()  # X needs confirmation.
                self.change_workspace('update-y')
                self.send(change)  # The snapshot disagrees with Y's new frame.
                self.assertEqual(self.receive(), 'snapshot')  # Hold the second read.
                self.wait_for(self.edit_button_visible, 'X was not confirmed')
                self.assertFalse(self.edit_button_visible(1))
                self.click(840, 194)
                self.type_draft()
                if change == 'missing-y':
                    self.click(1070, 484)
                    self.wait_for(self.chat_error, 'Missing Y remained usable during recheck')
                    self.click(64, 284)  # Explicitly redirect the draft to X.
                    self.wait_for(lambda: not self.chat_error(), 'X was unavailable')
                    self.send_draft('w')  # No stale session/create(Y) before this.
                else:
                    self.send_draft('y')  # Directory contents alone cannot block creation.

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

    def release_default(self, row):
        # Queue a save for Y. The FIFO writer waits for the UI to process
        # initializeDefault before dispatching this write, so the next input
        # cannot accidentally race ahead and protect an otherwise blank draft.
        self.reopen_directories(row)
        self.click(711, 389)
        self.click(816, 595)
        self.wait_for(lambda: not self.save_button_visible(), 'Save was not queued')
        self.send('release')
        self.assertEqual(self.receive(), ['/E', '/D', '/F'])
        self.wait_for(lambda: self.edit_button_visible(row), 'Save not confirmed')

    def test_late_default_does_not_restore_a_deleted_workspace(self):
        with self.desktop('default-delete'):
            self.click(450, 368)
            self.wait_for(lambda: self.edit_button_visible(1), 'Default workspace not listed')
            self.change_workspace('delete-default')
            self.wait_for(lambda: not self.text_mask(381, 20, 380).getbbox(), 'Default not removed')
            self.release_default(0)
            # A stale upsert without its environment has a title but no gear.
            restored = self.text_mask(381, 20, 380).getbbox()
            self.click(840, 194)
            self.type_draft()
            self.send_draft('y')
            self.assertIsNone(restored, 'Deleted default returned to workspace list')

    def test_late_default_respects_workspace_choice_and_draft(self):
        for action, target in [('picker', 'y'), ('sidebar', 'y'), ('draft', 'z'), ('untouched', 'w')]:
            with self.subTest(action=action), self.desktop('default'):
                if action == 'picker':
                    self.click(450, 368)
                    self.wait_for(lambda: self.edit_button_visible(1), 'Workspace Y not listed')
                    self.click(450, 400)
                    self.wait_for_home()
                elif action == 'sidebar':
                    self.click(85, 318)  # Folder Y, below the initial selection Z.
                elif action == 'draft':
                    self.type_draft()
                self.click(450, 368)
                self.release_default(1)
                self.click(840, 194)
                if action != 'draft':
                    self.type_draft()
                self.send_draft(target)

    def hold_first_default(self):
        self.send('refresh')  # UI round trip while the initial baseline is held.
        self.assertEqual(self.receive(), 'listed', 'Default requested before initial baseline')
        self.send('baseline')  # No workspaces or session history.
        self.assertEqual(self.receive(), 'blocked')
        self.wait_for(lambda: (bounds := self.text_mask(270, 28).getbbox()) and bounds[1] > 0,
                      'Ungrouped header did not render')
        return self.text_mask(270, 28)

    def test_first_default_waits_for_baseline_but_not_for_follow_echo(self):
        with self.desktop('default-new'):
            empty = self.hold_first_default()
            self.send('release')  # No corresponding workspace follow frame yet.
            self.wait_for(lambda: self.text_mask(270, 28) != empty, 'Default workspace did not appear')
            self.type_draft()
            self.send_draft('w')

    def test_first_default_cannot_assign_an_existing_draft_even_after_echo(self):
        with self.desktop('default-new'):
            empty = self.hold_first_default()
            self.type_draft()
            self.send('release')
            self.wait_for(lambda: self.text_mask(270, 28) != empty, 'Default workspace did not appear')
            self.change_workspace('late')
            self.click(1070, 484)
            self.wait_for(self.edit_button_visible, 'Send did not ask for a destination')
            self.click(450, 346)
            self.send_draft('w')


if __name__ == '__main__':
    unittest.main()
