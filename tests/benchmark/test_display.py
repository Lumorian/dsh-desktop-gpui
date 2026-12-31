"""Linux display isolation checks. No Harness, desktop build or Wayland session required."""
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from compare import HEIGHT, WIDTH, display_server, screen


class DisplayTests(unittest.TestCase):
    def test_visible_desktop_requires_opt_in(self):
        with patch('compare.shutil.which', return_value=None):
            with self.assertRaisesRegex(RuntimeError, 'Xvfb'):
                display_server({})
        with self.assertRaises(ValueError):
            display_server({'DSH_TEST_DISPLAY': 'typo'})
        self.assertEqual(display_server({'DSH_TEST_DISPLAY': 'xwayland'}), 'Xwayland')

    def test_private_screen_fits_native_viewport_and_restores_environment(self):
        env = dict(DISPLAY=':999', XAUTHORITY='old', WAYLAND_DISPLAY='wayland-test',
                   WAYLAND_SOCKET='42')
        original = env.copy()
        authority = os.environ.get('XAUTHORITY')
        self.assertEqual(display_server(env), 'Xvfb')
        with tempfile.TemporaryDirectory() as temp:
            with self.assertRaisesRegex(RuntimeError, 'interrupted'):
                with screen(Path(temp), env) as d:
                    self.assertNotEqual(env['DISPLAY'], os.environ.get('DISPLAY'))
                    self.assertNotIn('WAYLAND_DISPLAY', env)
                    self.assertNotIn('WAYLAND_SOCKET', env)
                    self.assertEqual(os.environ.get('XAUTHORITY'), authority)
                    root = d.screen().root.get_geometry()
                    self.assertEqual((root.width, root.height), (WIDTH, HEIGHT))
                    env['UNRELATED'] = 'preserved'
                    raise RuntimeError('interrupted')
        self.assertEqual(env, dict(original, UNRELATED='preserved'))
        self.assertEqual(os.environ.get('XAUTHORITY'), authority)


if __name__ == '__main__':
    unittest.main()
