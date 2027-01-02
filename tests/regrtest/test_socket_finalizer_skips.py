"""A socket's finalizer: nothing for a closed socket, a ResourceWarning
for an unclosed one, and a subclass's own __del__ still runs."""

import gc
import socket
import unittest
import warnings


class SocketFinalizerTests(unittest.TestCase):
    def collect_warnings(self, make):
        with warnings.catch_warnings(record=True) as caught:
            warnings.simplefilter("always")
            make()
            gc.collect()
        return [w for w in caught if issubclass(w.category, ResourceWarning)]

    def test_closed_socket_is_quiet(self):
        def make():
            for _ in range(50):
                s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
                s.close()
                a, b = socket.socketpair()
                a.close()
                b.close()

        self.assertEqual(self.collect_warnings(make), [])

    def test_unclosed_socket_warns(self):
        def make():
            s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            del s

        found = self.collect_warnings(make)
        self.assertEqual(len(found), 1)
        self.assertIn("unclosed", str(found[0].message))

    def test_subclass_del_runs(self):
        log = []

        class S(socket.socket):
            def __del__(self):
                log.append(self.fileno())

        def make():
            s = S(socket.AF_INET, socket.SOCK_STREAM)
            s.close()
            del s

        self.assertEqual(self.collect_warnings(make), [])
        self.assertEqual(log, [-1])

    def test_detached_socket_is_quiet(self):
        def make():
            s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            fd = s.detach()
            socket.socket(fileno=fd).close()

        self.assertEqual(self.collect_warnings(make), [])


if __name__ == "__main__":
    unittest.main()
