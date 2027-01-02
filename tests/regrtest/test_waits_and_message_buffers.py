"""Clocks that processes share, locks between processes and threads, and
messages read from and written to pipes through memoryviews."""

import asyncio
import io
import os
import pickle
import select
import selectors
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest

try:
    import multiprocessing
    CTX = multiprocessing.get_context("fork")
except (ImportError, ValueError):
    CTX = None


class Point:
    def __init__(self, x):
        self.x = x

    def __eq__(self, other):
        return type(other) is Point and other.x == self.x


class ClockTests(unittest.TestCase):
    def test_monotonic_is_the_systems(self):
        before = time.monotonic()
        out = subprocess.run(
            [sys.executable, "-c", "import time; print(repr(time.monotonic()))"],
            capture_output=True, text=True, check=True).stdout
        after = time.monotonic()
        self.assertGreater(before, 0)
        self.assertLessEqual(before - 0.05, float(out))
        self.assertLessEqual(float(out), after + 0.05)

    def test_forms_agree(self):
        for name in ("monotonic", "perf_counter"):
            with self.subTest(name):
                read, read_ns = getattr(time, name), getattr(time, name + "_ns")
                a, b, c = read(), read_ns(), read()
                self.assertIs(type(a), float)
                self.assertIs(type(b), int)
                self.assertLessEqual(a - 1e-3, b / 1e9)
                self.assertLessEqual(b / 1e9, c + 1e-3)
                info = time.get_clock_info(name)
                self.assertTrue(info.monotonic)
                self.assertFalse(info.adjustable)
                self.assertGreater(info.resolution, 0)
                self.assertLessEqual(info.resolution, 0.1)

    def test_never_goes_back(self):
        last = time.monotonic_ns()
        for _ in range(3000):
            now = time.monotonic_ns()
            self.assertGreaterEqual(now, last)
            last = now


class LoadsTests(unittest.TestCase):
    VALUES = [None, 1, (1, "x"), [1.5, {"a": b"b"}], {"k": (1, 2)}, Point(3)]

    def test_views(self):
        for protocol in range(pickle.HIGHEST_PROTOCOL + 1):
            for value in self.VALUES:
                data = pickle.dumps(value, protocol)
                for _ in range(3):
                    self.assertEqual(pickle.loads(memoryview(data)), value)
                    self.assertEqual(
                        pickle.loads(memoryview(bytearray(data))), value)
                    padded = memoryview(b"??" + data + b"!!!")
                    self.assertEqual(pickle.loads(padded[2:-3]), value)
                    stream = io.BytesIO()
                    stream.write(data)
                    with stream.getbuffer() as view:
                        self.assertEqual(pickle.loads(view), value)
                    self.assertEqual(stream.write(b"more"), 4)

    def test_views_are_free_again(self):
        data = bytearray(pickle.dumps([1, 2, 3]))
        for _ in range(20):
            view = memoryview(data)
            self.assertEqual(pickle.loads(view), [1, 2, 3])
            view.release()
            data.append(0)
            data.pop()

    def test_other_views(self):
        data = pickle.dumps((1, 2, 3), 4)
        spread = bytearray(2 * len(data))
        spread[::2] = data
        view = memoryview(spread)[::2]
        with self.assertRaises(BufferError):
            pickle.loads(view)
        view = memoryview(data)
        view.release()
        with self.assertRaises(ValueError):
            pickle.loads(view)
        with self.assertRaises((pickle.UnpicklingError, EOFError)):
            pickle.loads(memoryview(data)[:-1])


class StreamValueTests(unittest.TestCase):
    def test_value_after_changes(self):
        data = bytes(range(256)) * 2
        stream = io.BytesIO()
        stream.write(data)
        self.assertEqual(stream.getvalue(), data)
        self.assertEqual(stream.getvalue(), data)
        with stream.getbuffer() as view:
            view[0] = 255
            self.assertEqual(stream.getvalue()[:2], b"\xff\x01")
        self.assertEqual(stream.getvalue()[:2], b"\xff\x01")
        stream.seek(0)
        stream.write(b"abc")
        self.assertEqual(stream.getvalue(), b"abc" + data[3:])
        stream.seek(0)
        stream.write(data)
        self.assertEqual(stream.getvalue(), data)
        stream.write(data)
        self.assertEqual(stream.getvalue(), data * 2)
        stream.truncate(300)
        self.assertEqual(stream.getvalue(), (data * 2)[:300])
        stream.seek(0)
        stream.readinto(bytearray(4))
        stream.write(data)
        self.assertEqual(stream.getvalue(), data[:4] + data)
        self.assertEqual(data, bytes(range(256)) * 2)

    def test_value_after_readers(self):
        for _ in range(30):
            stream = io.BytesIO()
            self.assertEqual(stream.write(b"z" * 5000), 5000)
            stream.seek(4990)
            self.assertEqual(stream.read(), b"z" * 10)
            self.assertEqual(stream.getbuffer().nbytes, 5000)
            stream.writelines([b"y" * 300])
            self.assertEqual(len(stream.getvalue()), 5300)
            stream.close()
            with self.assertRaises(ValueError):
                stream.getvalue()


class PipeTests(unittest.TestCase):
    def setUp(self):
        self.r, self.w = os.pipe()
        self.addCleanup(os.close, self.r)
        self.addCleanup(os.close, self.w)

    def test_write_views(self):
        data = bytes(range(256)) * 8
        for source in (data, bytearray(data), memoryview(data),
                       memoryview(bytearray(data)), memoryview(data)[5:700],
                       memoryview(data).cast("I"),
                       memoryview(b"")):
            n = os.write(self.w, source)
            self.assertEqual(n, len(bytes(source)))
            if n:
                self.assertEqual(os.read(self.r, 5000), bytes(source))

    def test_write_refuses(self):
        view = memoryview(b"abc")
        view.release()
        with self.assertRaises(ValueError):
            os.write(self.w, view)
        with self.assertRaises(BufferError):
            os.write(self.w, memoryview(b"abcdef")[::2])
        with self.assertRaises(TypeError):
            os.write(self.w, "abc")

    def test_reads(self):
        os.write(self.w, b"abcdefgh")
        self.assertEqual(os.read(self.r, 0), b"")
        self.assertEqual(os.read(self.r, 1), b"a")
        self.assertEqual(os.read(self.r, 3), b"bcd")
        self.assertEqual(os.read(self.r, 1000), b"efgh")


class SocketTests(unittest.TestCase):
    def test_send_and_receive(self):
        a, b = socket.socketpair()
        with a, b:
            data = bytes(range(200))
            for source in (data, bytearray(data), memoryview(data)[3:77],
                           memoryview(bytearray(data))):
                want = bytes(source)
                self.assertEqual(a.send(source), len(want))
                self.assertEqual(b.recv(4096), want)
                a.sendall(source)
                into = bytearray(300)
                self.assertEqual(b.recv_into(into), len(want))
                self.assertEqual(into[:len(want)], want)
                self.assertEqual(into[len(want):], bytes(300 - len(want)))
                a.sendall(source)
                self.assertEqual(b.recvfrom(4096)[0], want)
            with self.assertRaises(TypeError):
                a.send("text")
            with self.assertRaises(BufferError):
                a.send(memoryview(data)[::2])
            a.shutdown(socket.SHUT_WR)
            self.assertEqual(b.recv(10), b"")


@unittest.skipIf(CTX is None, "needs a fork context")
class ProcessLockTests(unittest.TestCase):
    def test_lock(self):
        lock = CTX.Lock()
        for _ in range(200):
            with lock:
                self.assertFalse(lock.acquire(False))
                self.assertFalse(lock.acquire(timeout=0))
        self.assertTrue(lock.acquire())
        start = time.monotonic()
        self.assertFalse(lock.acquire(timeout=0.05))
        self.assertGreaterEqual(time.monotonic() - start, 0.045)
        lock.release()
        with self.assertRaises(ValueError):
            lock.release()

    def test_recursive_lock(self):
        lock = CTX.RLock()
        with lock, lock:
            self.assertTrue(lock.acquire(False))
            lock.release()
            seen = []
            t = threading.Thread(
                target=lambda: seen.append(lock.acquire(False)))
            t.start()
            t.join()
            self.assertEqual(seen, [False])
        with self.assertRaises(AssertionError):
            lock.release()

    def test_methods(self):
        lock = CTX.Lock()._semlock
        cls = type(lock)
        self.assertEqual(cls.__name__, "SemLock")
        self.assertIs(cls.acquire(lock), True)
        self.assertEqual(lock._count(), 1)
        self.assertTrue(lock._is_mine())
        self.assertTrue(lock._is_zero())
        self.assertIsNone(cls.release(lock))
        self.assertFalse(lock._is_mine())
        self.assertFalse(lock._is_zero())
        self.assertEqual((lock.kind, lock.maxvalue, lock.name), (1, 1, None))
        self.assertIs(type(lock.handle), int)
        self.assertIs(lock.acquire(block=True, timeout=None), True)
        self.assertIs(lock.acquire(block=False), False)
        self.assertIsNone(lock.__exit__(None, None, None))
        with self.assertRaises(TypeError):
            cls.acquire(3)
        with self.assertRaises(TypeError):
            lock.acquire(True, 1, 2)

    def test_bounded(self):
        s = CTX.BoundedSemaphore(2)
        with s, s:
            self.assertFalse(s.acquire(False))
        if sys.platform != "darwin":
            with self.assertRaises(ValueError):
                s.release()

    def test_condition_and_event(self):
        event = CTX.Event()
        self.assertFalse(event.wait(0.01))
        t = threading.Timer(0.02, event.set)
        t.start()
        self.assertTrue(event.wait(30))
        t.join()

    def test_wait_in_a_thread(self):
        lock = CTX.Lock()
        lock.acquire()
        got = []

        def wait():
            with lock:
                got.append(1)

        threads = [threading.Thread(target=wait) for _ in range(3)]
        for t in threads:
            t.start()
        time.sleep(0.02)
        self.assertEqual(got, [])
        lock.release()
        for t in threads:
            t.join(30)
        self.assertEqual(got, [1, 1, 1])

    def test_messages(self):
        here, there = CTX.Pipe()
        p = CTX.Process(target=echo, args=(there,))
        p.start()
        there.close()
        with here:
            for value in (1, "x", b"y" * 70000, [Point(1), Point(2)],
                          {"a": (1, 2)}):
                here.send(value)
                self.assertEqual(here.recv(), value)
            here.send_bytes(memoryview(b"0123456789" * 3000), 7, 20000)
            self.assertEqual(here.recv_bytes(),
                             (b"0123456789" * 3000)[7:20007])
            here.send_bytes(b"")
        p.join()
        self.assertEqual(p.exitcode, 0)


def echo(conn):
    for _ in range(5):
        conn.send(conn.recv())
    data = conn.recv_bytes()
    conn.send_bytes(data)
    os._exit(0 if conn.recv_bytes() == b"" else 1)


class SelectorTests(unittest.TestCase):
    def pipe(self):
        r, w = os.pipe()
        self.addCleanup(os.close, r)
        self.addCleanup(os.close, w)
        return r, w

    def test_negative_descriptors(self):
        if sys.platform != "win32":
            self.assertRaises(ValueError, select.select, [-1], [], [], 0)
        for name in "poll", "epoll":
            if hasattr(select, name):
                with self.assertRaisesRegex(ValueError, "negative"):
                    getattr(select, name)().register(-1)

    def test_socket_modes(self):
        a, b = socket.socketpair()
        with a, b, socket.socket() as c:
            for s in a, b, c:
                self.assertFalse(s.get_inheritable())
                self.assertIsNone(s.gettimeout())
                for t in 0.0, None, 3.0, 0.0, 2.5, None:
                    s.settimeout(t)
                    self.assertEqual(s.gettimeout(), t)
                    self.assertEqual(s.getblocking(), t != 0.0)
                    if sys.platform != "win32":
                        self.assertEqual(os.get_blocking(s.fileno()), t is None)
            a.setblocking(False)
            self.assertRaises(BlockingIOError, a.recv, 1)
            b.sendall(b"x")
            self.assertEqual(a.recv(5), b"x")
            a.settimeout(0.01)
            self.assertRaises(TimeoutError, a.recv, 1)
            a.settimeout(None)
            b.close()
            self.assertEqual(a.recv(5), b"")
            if hasattr(signal, "SIGPIPE"):
                self.assertRaises(OSError, a.send, b"y")

    @unittest.skipUnless(hasattr(select, "epoll"), "needs epoll")
    def test_epoll(self):
        r, w = self.pipe()
        with select.epoll() as e:
            self.assertFalse(e.closed)
            self.assertFalse(os.get_inheritable(e.fileno()))
            e.register(r, select.EPOLLIN)
            e.register(fd=w, eventmask=select.EPOLLOUT)
            self.assertRaises(FileExistsError, e.register, r)
            self.assertEqual(e.poll(0), [(w, select.EPOLLOUT)])
            e.modify(w, 0)
            self.assertEqual(e.poll(0.01), [])
            t = threading.Timer(0.02, os.write, (w, b"x"))
            t.start()
            self.assertEqual(e.poll(), [(r, select.EPOLLIN)])
            t.join()
            e.modify(w, select.EPOLLOUT | select.EPOLLET)
            self.assertEqual(sorted(e.poll(5)),
                             sorted([(r, select.EPOLLIN), (w, select.EPOLLOUT)]))
            self.assertEqual(e.poll(timeout=5, maxevents=9), [(r, select.EPOLLIN)])
            self.assertRaises(ValueError, e.poll, 0, 0)
            self.assertRaises(TypeError, e.poll, "x")
            e.unregister(r)
            self.assertRaises(FileNotFoundError, e.unregister, r)
            other = select.epoll.fromfd(os.dup(e.fileno()))
            self.assertIs(type(other), select.epoll)
            other.close()
        self.assertTrue(e.closed)
        e.close()
        for call in e.fileno, e.poll, e.__enter__, lambda: e.register(r):
            with self.assertRaisesRegex(ValueError, "closed epoll"):
                call()
        self.assertRaises(ValueError, select.epoll, 0)
        self.assertRaises(OSError, select.epoll, 1, 5)
        with self.assertRaises(TypeError):
            type("E", (select.epoll,), {})
        self.assertEqual(select.EPOLLET, 1 << 31)
        self.assertIs(selectors.DefaultSelector, selectors.EpollSelector)

    @unittest.skipUnless(os.path.isdir("/proc/self/fd"), "needs /proc")
    def test_dropped_epolls_close(self):
        if not hasattr(select, "epoll"):
            self.skipTest("needs epoll")
        before = len(os.listdir("/proc/self/fd"))
        for i in range(20):
            select.epoll()
        self.assertEqual(len(os.listdir("/proc/self/fd")), before)

    def test_loops_with_many_connections(self):
        async def echo(reader, writer):
            while line := await reader.readline():
                writer.write(line.upper())
                await writer.drain()
            writer.close()

        async def main():
            server = await asyncio.start_server(echo, "127.0.0.1", 0)
            port = server.sockets[0].getsockname()[1]
            pairs = [await asyncio.open_connection("127.0.0.1", port)
                     for i in range(20)]

            async def talk(i):
                reader, writer = pairs[i]
                for j in range(30):
                    writer.write(b"line %d %d\n" % (i, j))
                    line = await asyncio.wait_for(reader.readline(), 30)
                    self.assertEqual(line, b"LINE %d %d\n" % (i, j))
                writer.close()
                await writer.wait_closed()

            await asyncio.gather(*map(talk, range(20)))
            server.close()

        asyncio.run(main())


@unittest.skipUnless(CTX, "needs the fork start method")
class SharedMemoryTests(unittest.TestCase):
    def test_statvfs(self):
        here = os.statvfs(".")
        self.assertIs(type(here), os.statvfs_result)
        self.assertEqual(len(here), 10)
        self.assertEqual(here.f_namemax, here[9])
        self.assertGreater(here.f_blocks * here.f_frsize, 0)
        self.assertIsInstance(here.f_fsid, int)
        self.assertEqual(pickle.loads(pickle.dumps(here)), here)
        r, w = os.pipe()
        self.addCleanup(os.close, r)
        self.addCleanup(os.close, w)
        with open(__file__) as f:
            self.assertEqual(os.fstatvfs(f.fileno()).f_namemax,
                             os.statvfs(path=f.fileno()).f_namemax)
        self.assertIn(os.statvfs, os.supports_fd)
        with self.assertRaises(FileNotFoundError) as caught:
            os.statvfs("no/such/path")
        self.assertEqual(caught.exception.filename, "no/such/path")
        self.assertRaises(OSError, os.fstatvfs, 99999)
        self.assertRaises(TypeError, os.statvfs, None)
        self.assertRaises(TypeError, os.statvfs)
        self.assertRaises(TypeError, os.fstatvfs, "x")
        self.assertRaises(ValueError, os.statvfs, "a\0b")
        self.assertGreater(shutil.disk_usage(".").total, 0)

    def test_owners(self):
        with tempfile.TemporaryDirectory() as home:
            path = os.path.join(home, "f")
            with open(path, "w") as f:
                self.assertIsNone(os.chown(path, -1, -1))
                self.assertIsNone(os.chown(path, os.getuid(), -1))
                self.assertIsNone(os.chown(f.fileno(), -1, gid=-1))
                self.assertIsNone(os.fchown(f.fileno(), -1, -1))
                self.assertIsNone(os.lchown(path, -1, -1))
            self.assertIn(os.chown, os.supports_dir_fd)
            self.assertIn(os.chown, os.supports_follow_symlinks)
            with self.assertRaises(FileNotFoundError) as caught:
                os.chown(path + "x", -1, -1)
            self.assertEqual(caught.exception.filename, path + "x")
            self.assertRaises(TypeError, os.chown, path, "me", 1)
            self.assertRaises(TypeError, os.chown, path, 1)
            self.assertRaises(OverflowError, os.chown, path, -2, 1)
            self.assertRaises(ValueError, os.chown, 0, -1, -1,
                              follow_symlinks=False)

    def test_values_and_arrays(self):
        number = CTX.Value("i", 5)
        numbers = CTX.Array("d", [1.5, 2.5])

        def work():
            with number.get_lock():
                number.value += 1
            numbers[1] = 9.0

        kids = [CTX.Process(target=work) for i in range(3)]
        for kid in kids:
            kid.start()
        for kid in kids:
            kid.join()
        self.assertEqual(number.value, 8)
        self.assertEqual(numbers[:], [1.5, 9.0])


@unittest.skipUnless(hasattr(os, "fork"), "needs os.fork")
class ForkHookTests(unittest.TestCase):
    CODE = '''if True:
        import os, sys, threading, warnings
        warnings.simplefilter("ignore")
        seen = []

        class Kept:
            def __init__(self):
                self.lock = threading.RLock()

            def __iter__(self):
                yield from (1, 2)

            def reset(self):
                seen.append(sum(kept))

        kept = Kept()

        def again():
            kept.reset()
            with kept.lock:
                seen.append(threading.current_thread().name)

        def fails():
            raise KeyError("hook")

        os.register_at_fork(before=lambda: seen.append("before"),
                            after_in_child=again,
                            after_in_parent=lambda: seen.append("parent"))
        os.register_at_fork(after_in_child=fails)
        os.register_at_fork(after_in_child=kept.reset)
        for i in range(3):
            del seen[:]
            sys.stdout.flush()
            pid = os.fork()
            if not pid:
                code = seen == ["before", 3, threading.current_thread().name, 3]
                code = code and threading.active_count() == 1
                inner = os.fork()
                if not inner:
                    os._exit(7)
                code = code and os.waitpid(inner, 0)[1] >> 8 == 7
                os._exit(0 if code else 1)
            print(os.waitpid(pid, 0)[1], seen)
            t = threading.Thread(target=int)
            t.start()
            t.join()
        '''

    def test_hooks(self):
        p = subprocess.run([sys.executable, "-c", self.CODE],
                           capture_output=True, text=True)
        self.assertEqual(p.stdout, "0 ['before', 'parent']\n" * 3)
        self.assertEqual(p.returncode, 0)
        self.assertEqual(p.stderr.count("KeyError: 'hook'"), 6)
        self.assertEqual(p.stderr.count("Exception ignored in"), 6)


@unittest.skipUnless(hasattr(signal, "setitimer"), "needs setitimer")
class SignalTests(unittest.TestCase):
    class Rang(Exception):
        pass

    def setUp(self):
        def ring(*args):
            raise self.Rang

        old = signal.signal(signal.SIGALRM, ring)
        self.addCleanup(signal.signal, signal.SIGALRM, old)
        self.addCleanup(signal.setitimer, signal.ITIMER_REAL, 0)

    def ring_during(self, call, *args):
        for _ in range(3):
            signal.setitimer(signal.ITIMER_REAL, 0.02)
            with self.assertRaises(self.Rang):
                call(*args)

    def test_thread_lock(self):
        lock = threading.Lock()
        lock.acquire()
        self.ring_during(lock.acquire)
        self.ring_during(lock.acquire, True, 30)

    @unittest.skipIf(CTX is None, "needs a fork context")
    def test_process_lock(self):
        lock = CTX.Lock()
        lock.acquire()
        self.ring_during(lock.acquire)
        self.ring_during(lock.acquire, True, 30)

    def test_read(self):
        r, w = os.pipe()
        self.addCleanup(os.close, r)
        self.addCleanup(os.close, w)
        self.ring_during(os.read, r, 10)

    def test_sleep(self):
        self.ring_during(time.sleep, 30)


@unittest.skipUnless(hasattr(os, "wait4") and hasattr(os, "fork"),
                     "needs os.wait4")
class WaitTests(unittest.TestCase):
    def test_rusage(self):
        import resource
        for wait in (lambda pid: os.wait4(pid, 0), lambda pid: os.wait3(0)):
            p = subprocess.Popen([sys.executable, "-c", "pass"])
            pid, status, usage = wait(p.pid)
            p.returncode = os.waitstatus_to_exitcode(status)
            self.assertEqual((pid, status), (p.pid, 0))
            self.assertIsInstance(usage, resource.struct_rusage)
            self.assertEqual(len(usage), 16)
            self.assertEqual(usage[0], usage.ru_utime)
            self.assertEqual(usage[2], usage.ru_maxrss)
            self.assertGreater(usage.ru_maxrss, 0)
            self.assertIs(type(usage.ru_nvcsw), int)


if __name__ == "__main__":
    unittest.main()
