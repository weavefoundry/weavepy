"""SOCK_NONBLOCK and SOCK_CLOEXEC in a socket's type: they act on the
descriptor and aren't part of the type the socket reports."""

import socket
import unittest


@unittest.skipUnless(hasattr(socket, "SOCK_NONBLOCK"), "needs SOCK_NONBLOCK")
class TypeFlags(unittest.TestCase):
    def test_type(self):
        for flags in (0, socket.SOCK_NONBLOCK, socket.SOCK_CLOEXEC,
                      socket.SOCK_NONBLOCK | socket.SOCK_CLOEXEC):
            kind = socket.SOCK_STREAM | flags
            with socket.socket(socket.AF_INET, kind) as s:
                self.assertEqual(s.type, socket.SOCK_STREAM)
                self.assertIs(type(s.type), socket.SocketKind)
                self.assertFalse(s.get_inheritable())
                waits = not flags & socket.SOCK_NONBLOCK
                self.assertEqual(s.getblocking(), waits)
                self.assertEqual(s.gettimeout(), None if waits else 0.0)

    def test_nonblocking(self):
        kind = socket.SOCK_DGRAM | socket.SOCK_NONBLOCK
        with socket.socket(socket.AF_INET, kind) as s:
            s.bind(("127.0.0.1", 0))
            with self.assertRaises(BlockingIOError):
                s.recv(1)
            s.settimeout(None)
            self.assertTrue(s.getblocking())
            s.sendto(b"x", s.getsockname())
            self.assertEqual(s.recv(1), b"x")

    def test_default_timeout(self):
        old = socket.getdefaulttimeout()
        socket.setdefaulttimeout(30.0)
        try:
            with socket.socket(type=socket.SOCK_STREAM) as s:
                self.assertEqual(s.gettimeout(), 30.0)
            kind = socket.SOCK_STREAM | socket.SOCK_NONBLOCK
            with socket.socket(type=kind) as s:
                self.assertEqual(s.gettimeout(), 0.0)
        finally:
            socket.setdefaulttimeout(old)


if __name__ == "__main__":
    unittest.main()
