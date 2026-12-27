"""`os.DirEntry` kind and inode methods in hot loops.

`is_dir()`, `is_file()`, `is_symlink()` and `inode()` answer from what the
directory read stored, in place, once compiled code calls them; a kind the
read didn't know, a link to follow, or a keyword call takes the full
method. Each loop runs long enough for its function to compile and checks
every answer against `os.stat`/`os.lstat`.
"""

import os
import shutil
import stat
import tempfile
import unittest

ROUNDS = 3000


def kinds(entries):
    out = []
    for _ in range(ROUNDS):
        out = []
        for e in entries:
            out.append((e.name, e.is_dir(), e.is_file(), e.is_symlink()))
    return sorted(out)


def kinds_nofollow(entries):
    out = []
    for _ in range(ROUNDS):
        out = []
        for e in entries:
            out.append(
                (
                    e.name,
                    e.is_dir(follow_symlinks=False),
                    e.is_file(follow_symlinks=False),
                )
            )
    return sorted(out)


def inodes(entries):
    out = []
    for _ in range(ROUNDS):
        out = [(e.name, e.inode()) for e in entries]
    return sorted(out)


def expected(top, name, follow=True):
    path = os.path.join(top, name)
    try:
        st = os.stat(path) if follow else os.lstat(path)
    except OSError:
        return False, False
    return stat.S_ISDIR(st.st_mode), stat.S_ISREG(st.st_mode)


class DirEntryFastMethodTests(unittest.TestCase):
    def setUp(self):
        self.top = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.top)
        for name in ("a.txt", "b.txt"):
            with open(os.path.join(self.top, name), "w") as f:
                f.write(name)
        os.mkdir(os.path.join(self.top, "sub"))
        self.links = False
        if hasattr(os, "symlink"):
            try:
                os.symlink(os.path.join(self.top, "a.txt"), os.path.join(self.top, "to_file"))
                os.symlink(os.path.join(self.top, "sub"), os.path.join(self.top, "to_dir"))
                os.symlink(os.path.join(self.top, "gone"), os.path.join(self.top, "dangling"))
                self.links = True
            except OSError:
                pass

    def entries(self):
        with os.scandir(self.top) as it:
            return list(it)

    def test_kinds_follow(self):
        got = kinds(self.entries())
        want = []
        for name in os.listdir(self.top):
            d, f = expected(self.top, name)
            link = os.path.islink(os.path.join(self.top, name))
            want.append((name, d, f, link))
        self.assertEqual(got, sorted(want))

    def test_kinds_no_follow(self):
        got = kinds_nofollow(self.entries())
        want = sorted((name,) + expected(self.top, name, follow=False) for name in os.listdir(self.top))
        self.assertEqual(got, want)

    def test_links(self):
        if not self.links:
            self.skipTest("no symlinks")
        by_name = {e.name: e for e in self.entries()}
        for _ in range(ROUNDS):
            self.assertTrue(by_name["to_dir"].is_dir())
            self.assertFalse(by_name["to_dir"].is_dir(follow_symlinks=False))
            self.assertTrue(by_name["to_file"].is_file())
            self.assertTrue(by_name["to_file"].is_symlink())
            self.assertFalse(by_name["dangling"].is_file())
            self.assertFalse(by_name["dangling"].is_dir())
            self.assertTrue(by_name["dangling"].is_symlink())
            self.assertFalse(by_name["sub"].is_symlink())

    def test_inodes(self):
        got = inodes(self.entries())
        want = sorted((name, os.lstat(os.path.join(self.top, name)).st_ino) for name in os.listdir(self.top))
        self.assertEqual(got, want)

    def test_entries_outlive_their_files(self):
        entries = self.entries()
        before = kinds(entries)
        for name in os.listdir(self.top):
            path = os.path.join(self.top, name)
            if os.path.isdir(path) and not os.path.islink(path):
                shutil.rmtree(path)
            else:
                os.unlink(path)
        # (Kinds the directory read stored stay, and so does a followed
        # link's, which the entry's cached `stat()` result answers.)
        self.assertEqual(kinds(entries), before)
        if self.links:
            by_name = {e.name: e for e in entries}
            self.assertTrue(by_name["to_dir"].stat().st_mode & stat.S_IFDIR)

    @unittest.skipIf(os.name == "nt", "links are to files or to directories there")
    def test_followed_kind_is_the_cached_stat(self):
        if not self.links:
            self.skipTest("no symlinks")
        by_name = {e.name: e for e in self.entries()}
        link = by_name["to_file"]
        # The target replaced by a directory after the entry's first
        # followed look: the entry keeps answering from that look.
        self.assertTrue(link.is_file())
        os.unlink(os.path.join(self.top, "a.txt"))
        os.mkdir(os.path.join(self.top, "a.txt"))
        for _ in range(ROUNDS):
            self.assertTrue(link.is_file())
            self.assertFalse(link.is_dir())
        self.assertTrue(stat.S_ISREG(link.stat().st_mode))
        # A fresh entry looks again.
        fresh = {e.name: e for e in self.entries()}["to_file"]
        self.assertTrue(fresh.is_dir())

    def test_fd_listing(self):
        if os.scandir not in getattr(os, "supports_fd", set()):
            self.skipTest("no scandir(fd)")
        fd = os.open(self.top, os.O_RDONLY)
        try:
            with os.scandir(fd) as it:
                entries = list(it)
            got = kinds(entries)
        finally:
            os.close(fd)
        want = []
        for name in os.listdir(self.top):
            d, f = expected(self.top, name)
            want.append((name, d, f, os.path.islink(os.path.join(self.top, name))))
        self.assertEqual(got, sorted(want))

    def test_unbound_calls(self):
        entries = self.entries()
        is_dir, is_symlink = os.DirEntry.is_dir, os.DirEntry.is_symlink
        for _ in range(ROUNDS):
            for e in entries:
                self.assertEqual(is_dir(e), e.is_dir())
                self.assertEqual(is_symlink(e), e.is_symlink())
        with self.assertRaises(TypeError):
            is_dir(object())


if __name__ == "__main__":
    unittest.main()
