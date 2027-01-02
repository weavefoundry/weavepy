"""`os.DirEntry` attributes kept in the class's shared layout.

Entries store name, path and kind (plus an inode or a bytes path) in one
order and are laid down at once; the stat caches arrive later. Every
accessor must keep reading the right values across str, bytes and fd
listings, directories given with and without a trailing slash, and
non-ASCII names, and entries must keep working after their files go.
"""

import os
import shutil
import tempfile
import unittest


class ScandirEntryLayoutTests(unittest.TestCase):
    def setUp(self):
        self.top = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.top)
        self.names = {"a.txt", "b", "café.txt", "sub"}
        for name in ("a.txt", "b", "café.txt"):
            with open(os.path.join(self.top, name), "w") as f:
                f.write(name)
        os.mkdir(os.path.join(self.top, "sub"))
        if hasattr(os, "symlink"):
            try:
                os.symlink(os.path.join(self.top, "a.txt"), os.path.join(self.top, "link"))
                self.names.add("link")
            except OSError:
                pass

    def check_entries(self, top, entries, as_bytes=False):
        seen = set()
        for e in entries:
            name = os.fsdecode(e.name) if as_bytes else e.name
            seen.add(name)
            self.assertIsInstance(e.name, bytes if as_bytes else str)
            self.assertIsInstance(e.path, bytes if as_bytes else str)
            self.assertEqual(e.path, os.path.join(top, e.name))
            self.assertEqual(os.fspath(e), e.path)
            self.assertEqual(repr(e), f"<DirEntry {e.name!r}>")
            full = os.path.join(self.top, name)
            self.assertEqual(e.is_dir(), os.path.isdir(full))
            self.assertEqual(e.is_file(), os.path.isfile(full))
            self.assertEqual(e.is_symlink(), os.path.islink(full))
            self.assertEqual(e.inode(), os.lstat(full).st_ino)
            self.assertEqual(e.stat().st_mode, os.stat(full).st_mode)
            self.assertEqual(
                e.stat(follow_symlinks=False).st_mode, os.lstat(full).st_mode
            )
            # (Cached: the same result again.)
            self.assertIs(e.stat(), e.stat())
        self.assertEqual(seen, self.names)

    def test_str_listing(self):
        for _ in range(200):
            with os.scandir(self.top) as it:
                self.check_entries(self.top, list(it))

    def test_trailing_slash(self):
        top = self.top + os.sep
        for _ in range(50):
            with os.scandir(top) as it:
                self.check_entries(top, list(it))

    def test_bytes_listing(self):
        top = os.fsencode(self.top)
        for _ in range(50):
            with os.scandir(top) as it:
                self.check_entries(top, list(it), as_bytes=True)

    def test_mixed_listings(self):
        top_b = os.fsencode(self.top)
        for _ in range(50):
            with os.scandir(self.top) as it:
                self.check_entries(self.top, list(it))
            with os.scandir(top_b) as it:
                self.check_entries(top_b, list(it), as_bytes=True)

    @unittest.skipUnless(os.scandir in os.supports_fd, "scandir(fd) unsupported")
    def test_fd_listing(self):
        fd = os.open(self.top, os.O_RDONLY)
        self.addCleanup(os.close, fd)
        for _ in range(50):
            with os.scandir(fd) as it:
                entries = list(it)
            self.assertEqual({e.name for e in entries}, self.names)
            for e in entries:
                self.assertEqual(e.path, e.name)
                full = os.path.join(self.top, e.name)
                self.assertEqual(e.is_dir(), os.path.isdir(full))
                self.assertEqual(e.inode(), os.lstat(full).st_ino)
                self.assertEqual(e.stat(follow_symlinks=False).st_ino, e.inode())

    def test_entries_outlive_their_files(self):
        with os.scandir(self.top) as it:
            entries = {e.name: e for e in it}
        ino = os.lstat(os.path.join(self.top, "b")).st_ino
        os.remove(os.path.join(self.top, "b"))
        e = entries["b"]
        if os.name == "nt":
            # A directory read has no inodes there.
            with self.assertRaises(FileNotFoundError):
                e.inode()
        else:
            self.assertEqual(e.inode(), ino)
        self.assertTrue(e.is_file())
        self.assertEqual(e.name, "b")

    def test_walk(self):
        for _ in range(50):
            found = []
            for root, dirs, files in os.walk(self.top):
                found.append((root, sorted(dirs), sorted(files)))
            self.assertEqual(found[0][0], self.top)
            self.assertEqual(found[0][1], ["sub"])
            self.assertEqual(len(found), 2)


if __name__ == "__main__":
    unittest.main()
