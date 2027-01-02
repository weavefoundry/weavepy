"""Containers past a few megabytes keep their contents as they grow.

A large block that grows is given room ahead, and later growth happens in
place.
"""

import unittest

COUNT = 700_000


def chunks(n, size):
    for start in range(0, n, size):
        yield range(start, min(start + size, n))


class GrowthTests(unittest.TestCase):
    def check_list(self, items):
        self.assertEqual(len(items), COUNT)
        self.assertEqual(items[0], 0)
        self.assertEqual(items[-1], COUNT - 1)
        self.assertEqual(sum(items), COUNT * (COUNT - 1) // 2)

    def test_lists(self):
        for _ in range(2):
            appended = []
            for i in range(COUNT):
                appended.append(i)
            self.check_list(appended)
            self.check_list([i for i in range(COUNT)])
            extended = []
            for part in chunks(COUNT, 1000):
                extended.extend(part)
            self.check_list(extended)
            # Shrinks, and grows again.
            del extended[1000:]
            for part in chunks(COUNT, 50_000):
                extended[part.start:] = part
            self.check_list(extended)

    def test_dictionaries_and_sets(self):
        for _ in range(2):
            squares = {i: i * i for i in range(COUNT)}
            self.assertEqual(len(squares), COUNT)
            self.assertEqual(squares[COUNT - 1], (COUNT - 1) ** 2)
            self.assertEqual(sum(squares), COUNT * (COUNT - 1) // 2)
            for i in range(0, COUNT, 2):
                del squares[i]
            for i in range(COUNT, COUNT + COUNT // 2):
                squares[i] = i
            self.assertEqual(len(squares), COUNT)
            self.assertEqual(list(squares)[:2], [1, 3])
            self.assertEqual(len(set(i for i in range(COUNT))), COUNT)

    def test_text_and_bytes(self):
        text, data = "", bytearray()
        for i in range(COUNT // 10):
            text += "0123456789abcdefghij0123456789abcdefghij"
            data += b"0123456789abcdefghij0123456789abcdefghij"
        self.assertEqual(len(text), COUNT * 4)
        self.assertEqual(text.count("j0"), COUNT // 5 - 1)
        self.assertEqual(data, text.encode())


if __name__ == "__main__":
    unittest.main()
