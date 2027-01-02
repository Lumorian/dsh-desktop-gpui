"""Check release publication without touching the real dist directory."""
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'packaging'))
import bundle


class Publication(unittest.TestCase):
    def setUp(self):
        self.dist = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(patch.object(bundle, 'DIST', self.dist))
        self.write = self.enterContext(patch.object(bundle, 'write_archive'))
        self.write.side_effect = lambda build, path: path.write_bytes(build)
        self.archive = bundle.package(b'previous')

    def test_interrupted_write(self):
        def interrupt(build, path):
            path.write_bytes(b'partial')
            raise OSError('out of space')

        self.write.side_effect = interrupt
        with self.assertRaises(OSError):
            bundle.package(b'new')
        self.assertEqual(list(self.dist.iterdir()), [self.archive])
        self.assertEqual(self.archive.read_bytes(), b'previous')

    def test_only_publish_after_verification(self):
        def verify(candidate):
            self.assertEqual(candidate.name, self.archive.name)
            self.assertEqual(self.archive.read_bytes(), b'previous')
            if candidate.read_bytes() != b'good':
                raise ValueError('release test failed')

        with self.assertRaises(ValueError):
            bundle.package(b'bad', verify=verify)
        self.assertEqual(list(self.dist.iterdir()), [self.archive])
        self.assertEqual(self.archive.read_bytes(), b'previous')
        self.assertEqual(bundle.package(b'good', verify=verify), self.archive)
        self.assertEqual(self.archive.read_bytes(), b'good')
        self.assertEqual(list(self.dist.iterdir()), [self.archive])


if __name__ == '__main__':
    unittest.main()
