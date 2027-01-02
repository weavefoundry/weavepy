"""The system's own numbers: socket options reach the option that they name,
and ``os.stat`` tells files apart."""

import asyncio
import errno
import os
import socket
import struct
import sys
import tempfile
import unittest

LINUX = sys.platform == "linux"
MAC = sys.platform == "darwin"
WINDOWS = sys.platform == "win32"


class Numbers(unittest.TestCase):
    def check(self, **numbers):
        for name, value in numbers.items():
            self.assertEqual(int(getattr(socket, name)), value, name)

    def test_the_same_on_all(self):
        self.check(
            AF_INET=2,
            IPPROTO_ICMPV6=58,
            IPPROTO_RAW=255,
            INADDR_BROADCAST=0xFFFFFFFF,
            INADDR_NONE=0xFFFFFFFF,
            INADDR_LOOPBACK=0x7F000001,
            NI_MAXHOST=1025,
            TCP_NODELAY=1,
        )
        self.assertGreaterEqual(socket.SOMAXCONN, 5)

    @unittest.skipUnless(LINUX, "Linux's numbers")
    def test_linux(self):
        self.check(
            AF_INET6=10, AF_NETLINK=16, IP_TOS=1, IP_TTL=2, IP_MULTICAST_TTL=33,
            IP_MULTICAST_LOOP=34, IP_ADD_MEMBERSHIP=35, TCP_KEEPIDLE=4,
            TCP_KEEPINTVL=5, TCP_KEEPCNT=6, TCP_USER_TIMEOUT=18, SO_PEERCRED=17,
            MSG_NOSIGNAL=0x4000,
        )

    @unittest.skipUnless(MAC, "macOS's numbers")
    def test_macos(self):
        self.check(
            AF_INET6=30, IP_TOS=3, IP_TTL=4, IP_MULTICAST_TTL=10,
            IP_ADD_MEMBERSHIP=12, TCP_KEEPALIVE=16, TCP_KEEPINTVL=257,
            TCP_KEEPCNT=258, SO_LINGER=128,
        )
        self.assertFalse(hasattr(socket, "TCP_KEEPIDLE"))

    @unittest.skipUnless(WINDOWS, "Windows' numbers")
    def test_windows(self):
        self.check(
            AF_INET6=23, SOL_SOCKET=0xFFFF, SO_REUSEADDR=4, SO_TYPE=0x1008,
            SO_ERROR=0x1007, SO_EXCLUSIVEADDRUSE=-5, IP_TTL=4, IPV6_V6ONLY=27,
            TCP_KEEPIDLE=3,
        )
        self.assertFalse(hasattr(socket, "SO_REUSEPORT"))
        self.assertFalse(hasattr(socket, "AF_UNIX"))


class Options(unittest.TestCase):
    def round_trip(self, sock, level, option, value):
        sock.setsockopt(level, option, value)
        self.assertEqual(sock.getsockopt(level, option), value)

    def test_options_of_ip(self):
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
            self.round_trip(s, socket.IPPROTO_IP, socket.IP_TTL, 7)
            self.round_trip(s, socket.IPPROTO_IP, socket.IP_MULTICAST_TTL, 3)
            self.round_trip(s, socket.IPPROTO_IP, socket.IP_MULTICAST_LOOP, 0)
            self.assertEqual(s.getsockopt(socket.IPPROTO_IP, socket.IP_TTL), 7)

    def test_options_of_tcp(self):
        with socket.socket() as s:
            idle = getattr(socket, "TCP_KEEPIDLE", None) or socket.TCP_KEEPALIVE
            self.round_trip(s, socket.IPPROTO_TCP, idle, 77)
            self.round_trip(s, socket.IPPROTO_TCP, socket.TCP_KEEPINTVL, 11)
            self.round_trip(s, socket.IPPROTO_TCP, socket.TCP_KEEPCNT, 5)
            self.assertEqual(s.getsockopt(socket.IPPROTO_TCP, idle), 77)

    def test_options_of_sockets(self):
        for kind in (socket.SOCK_STREAM, socket.SOCK_DGRAM):
            with socket.socket(socket.AF_INET, kind) as s:
                self.assertEqual(s.getsockopt(socket.SOL_SOCKET, socket.SO_TYPE), kind)
                self.assertEqual(s.getsockopt(socket.SOL_SOCKET, socket.SO_ERROR), 0)
        with socket.socket() as s:
            layout = "HH" if WINDOWS else "ii"
            s.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack(layout, 1, 5))
            data = s.getsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.calcsize(layout))
            on, seconds = struct.unpack(layout, data)
            self.assertEqual((bool(on), seconds), (True, 5))
            with self.assertRaises(OSError):
                s.setsockopt(socket.IPPROTO_IP, 9999, 1)
            with self.assertRaises(OSError):
                s.getsockopt(socket.IPPROTO_IP, 9999)

    def test_ipv6(self):
        try:
            server = socket.create_server(("::1", 0), family=socket.AF_INET6)
        except OSError:
            self.skipTest("no IPv6 here")
        with server:
            self.assertEqual(server.family, socket.AF_INET6)
            port = server.getsockname()[1]
            found = socket.getaddrinfo("::1", port, type=socket.SOCK_STREAM)
            self.assertEqual(found[0][0], socket.AF_INET6)
            with socket.create_connection(("::1", port)) as client:
                peer, address = server.accept()
                with peer:
                    client.sendall(b"six")
                    self.assertEqual(peer.recv(10), b"six")
                    self.assertEqual(address[0], "::1")
        packed = socket.inet_pton(socket.AF_INET6, "::1")
        self.assertEqual(socket.inet_ntop(socket.AF_INET6, packed), "::1")

    def test_a_server_and_client_in_one_loop(self):
        async def main():
            async def serve(reader, writer):
                name = writer.get_extra_info("peername")
                writer.write((await reader.readline()).upper() + str(name[0]).encode())
                await writer.drain()
                writer.close()

            server = await asyncio.start_server(serve, "127.0.0.1", 0)
            port = server.sockets[0].getsockname()[1]
            reader, writer = await asyncio.open_connection("127.0.0.1", port)
            writer.write(b"hello\n")
            await writer.drain()
            data = await asyncio.wait_for(reader.read(), 20)
            writer.close()
            server.close()
            return data

        self.assertEqual(asyncio.run(main()), b"HELLO\n127.0.0.1")


class Files(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = folder.name

    def path(self, name, data=b""):
        path = os.path.join(self.folder, name)
        with open(path, "wb") as f:
            f.write(data)
        return path

    def test_identity(self):
        a, b = self.path("a", b"1"), self.path("b", b"1")
        self.assertFalse(os.path.samefile(a, b))
        self.assertFalse(os.path.samefile(a, self.folder))
        self.assertFalse(os.path.samefile(self.folder, os.path.dirname(self.folder)))
        self.assertTrue(os.path.samefile(a, os.path.join(self.folder, ".", "a")))
        with open(a, "rb") as f:
            st = os.fstat(f.fileno())
            self.assertTrue(os.path.samestat(st, os.stat(a)))
            self.assertFalse(os.path.samestat(st, os.stat(b)))
        with os.scandir(self.folder) as entries:
            found = {e.name: e.inode() for e in entries}
        self.assertEqual(found, {"a": os.stat(a).st_ino, "b": os.stat(b).st_ino})

    def test_links_and_times(self):
        a = self.path("a", b"12345")
        self.assertEqual((os.stat(a).st_nlink, os.stat(a).st_size), (1, 5))
        try:
            os.link(a, os.path.join(self.folder, "c"))
        except OSError:
            pass
        else:
            self.assertEqual(os.stat(a).st_nlink, 2)
            self.assertTrue(os.path.samefile(a, os.path.join(self.folder, "c")))
        when = 1_600_000_000_123_456_700
        os.utime(a, ns=(when, when))
        self.assertEqual(os.stat(a).st_mtime_ns // 1000, when // 1000)
        self.assertAlmostEqual(os.stat(a).st_mtime, when / 1e9, places=3)

    def test_open_with_modes(self):
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
        for number, mode in enumerate((0o777, 0o644, 0o600, 0o666)):
            path = os.path.join(self.folder, "new%d" % number)
            os.close(os.open(path, flags, mode))
            with self.assertRaises(FileExistsError) as caught:
                os.open(path, flags, mode)
            self.assertEqual(caught.exception.errno, errno.EEXIST)
        path = os.path.join(self.folder, "plain")
        os.close(os.open(path, flags))
        self.assertTrue(os.path.isfile(path))


class WindowsNames(unittest.TestCase):
    def test_windows_error(self):
        if WINDOWS:
            self.assertIs(WindowsError, OSError)
        else:
            with self.assertRaises(NameError):
                WindowsError

    @unittest.skipUnless(WINDOWS, "Windows only")
    def test_add_dll_directory(self):
        with tempfile.TemporaryDirectory() as folder:
            with os.add_dll_directory(folder) as added:
                self.assertEqual(repr(added), "<AddedDllDirectory(%r)>" % folder)
            self.assertEqual(repr(added), "<AddedDllDirectory()>")
        with self.assertRaises(OSError):
            os.add_dll_directory(os.path.join(folder, "gone"))

    @unittest.skipUnless(WINDOWS, "Windows only")
    def test_sockets_of_multiprocessing(self):
        import _multiprocessing

        a, b = socket.socketpair()
        a, b = a.detach(), b.detach()
        self.assertEqual(_multiprocessing.send(a, b"abc"), 3)
        self.assertEqual(_multiprocessing.recv(b, 10), b"abc")
        _multiprocessing.closesocket(a)
        _multiprocessing.closesocket(b)
        with self.assertRaises(OSError):
            _multiprocessing.closesocket(a)


if __name__ == "__main__":
    unittest.main()
