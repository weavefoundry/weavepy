"""Programs started by subprocess, with every option that a start can have,
and weak references to objects of many kinds across young collections."""

import errno
import gc
import os
import signal
import subprocess
import sys
import tempfile
import threading
import unittest
import weakref

POSIX = os.name == "posix"
SHOW = [sys.executable, "-I", "-S", "-c"]


def said(code, *args, **options):
    done = subprocess.run(SHOW + [code, *args], stdout=subprocess.PIPE,
                          text=True, **options)
    if done.returncode:
        raise AssertionError(done)
    return done.stdout.strip()


@unittest.skipUnless(POSIX, "POSIX only")
class StartTests(unittest.TestCase):
    def test_streams(self):
        code = "import sys; sys.stdout.write(sys.stdin.read()[::-1]);" \
               "sys.stderr.write('e')"
        done = subprocess.run(SHOW + [code], input=b"abc",
                              capture_output=True)
        self.assertEqual((done.stdout, done.stderr), (b"cba", b"e"))
        done = subprocess.run(SHOW + [code], input=b"abc",
                              stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT)
        self.assertEqual(sorted(done.stdout), sorted(b"cbae"))
        with tempfile.TemporaryFile() as out:
            subprocess.run(["/bin/echo", "x"], stdout=out, check=True)
            subprocess.run(["/bin/echo", "y"], stdout=out, check=True)
            out.seek(0)
            self.assertEqual(out.read(), b"x\ny\n")

    def test_streams_in_each_others_way(self):
        # The parent's own standard streams are closed, so that the pipes
        # get their numbers.
        code = """if 1:
            import os, subprocess, sys
            closed = [int(c) for c in sys.argv[1]]
            out = os.dup(1)
            for fd in closed:
                os.close(fd)
            done = subprocess.run(["/bin/sh", "-c", "cat; echo e >&2"],
                                  input=b"in ", stdout=subprocess.PIPE,
                                  stderr=subprocess.PIPE)
            os.write(out, done.stdout + done.stderr)
        """
        for closed in "0", "1", "2", "01", "02", "12", "012":
            with self.subTest(closed=closed):
                self.assertEqual(said(code, closed), "in e")

    def test_descriptors(self):
        listed = "ls /dev/fd/ >/dev/null; for i in 3 4 5 6 7 8 9; do" \
                 " (: <&$i) 2>/dev/null && printf $i; done; :"
        r, w = os.pipe()
        self.addCleanup(os.close, r)
        self.addCleanup(os.close, w)
        for fd in 7, 9:
            os.dup2(r, fd, inheritable=True)
            self.addCleanup(os.close, fd)

        def seen(**options):
            return subprocess.check_output(["/bin/sh", "-c", listed],
                                           text=True, **options)

        self.assertEqual(seen(), "")
        self.assertEqual(seen(pass_fds=(9,)), "9")
        self.assertEqual(seen(pass_fds=(9, 7)), "79")
        self.assertEqual(seen(close_fds=False), "79")
        os.set_inheritable(9, False)
        self.assertEqual(seen(close_fds=False), "7")
        self.assertEqual(seen(pass_fds=(9,)), "9")
        self.assertFalse(os.get_inheritable(9))
        many = [os.dup(r) for i in range(200)]
        try:
            self.assertEqual(seen(pass_fds=(9,)), "9")
        finally:
            for fd in many:
                os.close(fd)

    def test_directory_and_environment(self):
        with tempfile.TemporaryDirectory() as home:
            home = os.path.realpath(home)
            self.assertEqual(
                subprocess.check_output(["/bin/pwd"], cwd=home, text=True),
                home + "\n")
            script = os.path.join(home, "tool")
            with open(script, "w") as f:
                f.write("#!/bin/sh\necho here $WORD\n")
            os.chmod(script, 0o755)
            self.assertEqual(
                subprocess.check_output(["./tool"], cwd=home, text=True,
                                        env={"WORD": "there"}),
                "here there\n")
            os.environ["WORD"] = "again"
            self.addCleanup(os.environ.pop, "WORD")
            self.assertEqual(
                subprocess.check_output([script], text=True),
                "here again\n")
            self.assertEqual(
                subprocess.check_output(["tool"], text=True, env={
                    "PATH": "/no/such:" + home, "WORD": "found"}),
                "here found\n")

    def test_errors(self):
        with tempfile.TemporaryDirectory() as home:
            plain = os.path.join(home, "plain")
            with open(plain, "w") as f:
                f.write("no program")
            for args, options, number, name in [
                (["/no/such/program"], {}, errno.ENOENT, "/no/such/program"),
                (["no-such-program-x"], {}, errno.ENOENT,
                 "no-such-program-x"),
                ([plain], {}, errno.EACCES, plain),
                ([home], {}, errno.EACCES, home),
                ([plain + "/x"], {}, errno.ENOTDIR, plain + "/x"),
                (["/bin/echo"], {"cwd": "/no/such"}, errno.ENOENT,
                 "/no/such"),
                (["/bin/echo"], {"cwd": plain}, errno.ENOTDIR, plain),
            ]:
                with self.subTest(args=args, **options):
                    with self.assertRaises(OSError) as caught:
                        subprocess.run(args, **options)
                    self.assertEqual(caught.exception.errno, number)
                    self.assertEqual(caught.exception.filename, name)
            os.chmod(plain, 0o755)
            with self.assertRaises(OSError) as caught:
                subprocess.run([plain])
            self.assertEqual(caught.exception.errno, errno.ENOEXEC)
        with self.assertRaises(ChildProcessError):
            os.waitpid(-1, os.WNOHANG)

    def test_sessions_and_groups(self):
        code = "import os; print(os.getpid() == os.getsid(0)," \
               " os.getpid() == os.getpgid(0))"
        self.assertEqual(said(code), "False False")
        self.assertEqual(said(code, start_new_session=True), "True True")
        self.assertEqual(said(code, process_group=0), "False True")
        code = "import os; print(os.umask(0))"
        self.assertEqual(said(code, umask=0o27), str(0o27))

    def test_signals(self):
        code = """if 1:
            import signal
            print(*[int(signal.getsignal(s) or 0) if s != signal.SIGINT
                    else int(signal.getsignal(s) == signal.SIG_IGN)
                    for s in (signal.SIGUSR1, signal.SIGUSR2,
                              signal.SIGHUP, signal.SIGINT)],
                  signal.SIGTERM in signal.pthread_sigmask(
                      signal.SIG_BLOCK, []))
        """
        for sig, handler in [(signal.SIGUSR1, lambda *a: None),
                             (signal.SIGUSR2, signal.SIG_IGN)]:
            self.addCleanup(signal.signal, sig, signal.signal(sig, handler))
        self.assertEqual(said(code), "0 1 0 0 False")
        signal.pthread_sigmask(signal.SIG_BLOCK, [signal.SIGTERM])
        try:
            self.assertEqual(said(code), "0 1 0 0 True")
            self.assertIn(signal.SIGTERM,
                          signal.pthread_sigmask(signal.SIG_BLOCK, []))
        finally:
            signal.pthread_sigmask(signal.SIG_UNBLOCK, [signal.SIGTERM])
        self.assertEqual(signal.pthread_sigmask(signal.SIG_BLOCK, []), set())
        # The handlers are still the parent's.
        hits = []
        signal.signal(signal.SIGUSR1, lambda *a: hits.append(a[0]))
        signal.raise_signal(signal.SIGUSR1)
        self.assertEqual(hits, [signal.SIGUSR1])
        self.assertEqual(
            subprocess.run(["/bin/sh", "-c", "kill -PIPE $$"]).returncode,
            -signal.SIGPIPE)

    def test_signals_ignored_at_the_start(self):
        code = """if 1:
            import os, signal
            print([int(signal.getsignal(s)) for s in
                   (signal.SIGHUP, signal.SIGINT, signal.SIGUSR1)])
            os.kill(os.getpid(), signal.SIGINT)
            print("still here")
        """
        for sig in signal.SIGHUP, signal.SIGINT:
            self.addCleanup(signal.signal, sig,
                            signal.signal(sig, signal.SIG_IGN))
        self.assertEqual(said(code), "[1, 1, 0]\nstill here")

    def test_preexec_fn(self):
        r, w = os.pipe()
        self.addCleanup(os.close, r)
        subprocess.run(["/bin/echo"], stdout=subprocess.DEVNULL,
                       preexec_fn=lambda: os.write(w, b"ran"), check=True)
        os.close(w)
        self.assertEqual(os.read(r, 9), b"ran")
        with self.assertRaises(subprocess.SubprocessError):
            subprocess.run(["/bin/echo"], preexec_fn=lambda: 1 / 0)

    def test_many_threads(self):
        wrong = []

        def work(n):
            for i in range(8):
                got = subprocess.check_output(["/bin/echo", f"{n} {i}"],
                                              text=True)
                if got != f"{n} {i}\n":
                    wrong.append(got)

        threads = [threading.Thread(target=work, args=(n,))
                   for n in range(8)]
        for thread in threads:
            thread.start()
        x = 0
        for i in range(200_000):
            x += i
        for thread in threads:
            thread.join()
        self.assertEqual(wrong, [])
        self.assertEqual(x, 199_999 * 100_000)

    @unittest.skipUnless(os.name == "posix", "needs POSIX")
    def test_without_streams_of_its_own(self):
        # (In a program of its own, whose streams are closed one by one: the
        # pipe that tells of a failed start may then take their places.)
        code = (
            "import os, subprocess, sys\n"
            "out = os.dup(1)\n"
            "for closed in ((0,), (1,), (0, 1), (0, 1, 2)):\n"
            "    kept = [(fd, os.dup(fd)) for fd in closed]\n"
            "    for fd in closed:\n"
            "        os.close(fd)\n"
            "    said = []\n"
            "    for close_fds in (True, False):\n"
            "        try:\n"
            "            p = subprocess.Popen([sys.executable, '-c',\n"
            "                \"print('AssertionError:0:kept open')\"],\n"
            "                stdout=None if 1 in closed else\n"
            "                    subprocess.DEVNULL,\n"
            "                close_fds=close_fds)\n"
            "            p.wait()\n"
            "            said.append('started')\n"
            "        except BaseException as e:\n"
            "            said.append(repr(e))\n"
            "        try:\n"
            "            subprocess.Popen(['/no/such/program'],\n"
            "                             close_fds=close_fds)\n"
            "        except OSError as e:\n"
            "            said.append(type(e).__name__)\n"
            "    for fd, copy in kept:\n"
            "        os.dup2(copy, fd)\n"
            "        os.close(copy)\n"
            "    os.write(out, (' '.join(said) + '\\n').encode())\n"
        )
        done = subprocess.run([sys.executable, "-c", code],
                              capture_output=True, text=True)
        self.assertEqual(done.stderr, "")
        self.assertEqual(
            done.stdout,
            "started FileNotFoundError started FileNotFoundError\n" * 4)


class WeakTests(unittest.TestCase):
    def test_kinds(self):
        class Plain:
            def method(self):
                pass

        def steps():
            yield 1

        makers = {
            "instance": Plain,
            "class": lambda: type("C", (), {}),
            "function": lambda: lambda: None,
            "generator": steps,
            "set": lambda: {1, 2},
            "frozenset": lambda: frozenset([1, 2]),
            "code": lambda: compile("1", "x", "eval"),
            "module": lambda: type(gc)("m"),
        }
        others = [Plain() for i in range(500)]
        kept = [weakref.ref(x) for x in others]
        for name, make in makers.items():
            with self.subTest(kind=name):
                told = []
                target = make()
                ref = weakref.ref(target, lambda r: told.append(name))
                gc.collect(0)
                self.assertIs(ref(), target)
                del target
                gc.collect(0)
                gc.collect(1)
                gc.collect()
                self.assertIsNone(ref())
                self.assertEqual(told, [name])
        self.assertTrue(all(r() is x for r, x in zip(kept, others)))
        dead = others.pop()
        ref = weakref.ref(dead)
        del dead
        self.assertIsNone(ref())
        self.assertIsNone(kept.pop()())


if __name__ == "__main__":
    unittest.main()
