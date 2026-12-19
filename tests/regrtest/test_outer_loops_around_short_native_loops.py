"""Hot outer loops whose bodies hold short counted loops.

The inner loops here run a handful of iterations each time they are
entered, between statements of the outer loop that are slices,
comprehensions, calls of nested functions and stores, and the outer loop
runs long. Whichever tier ends up running which part, every check
compares the whole result with a model computed another way.
"""

import unittest


def model_rounds(rounds, size=4):
    state = list(range(size * size))
    box = [(i * 7 + 3) % 251 for i in range(256)]
    total = 0
    for r in range(rounds):
        state = [box[v % 256] for v in state]
        rows = [state[i * size:(i + 1) * size] for i in range(size)]
        rows = [row[i:] + row[:i] for i, row in enumerate(rows)]
        cols = [[rows[i][j] for i in range(size)] for j in range(size)]
        mixed = []
        for c in cols:
            s = 0
            for v in c:
                s ^= v
            mixed.append([(v * 2) ^ s ^ (r & 0xff) for v in c])
        state = [mixed[j][i] & 0xffff
                 for i in range(size) for j in range(size)]
        total += sum(state)
    return total, state


class RoundTests(unittest.TestCase):
    def test_nested_function_rounds(self):
        def run(rounds):
            box = [(i * 7 + 3) % 251 for i in range(256)]

            def mix(col, r):
                s = 0
                for v in col:
                    s ^= v
                return [(v * 2) ^ s ^ (r & 0xff) for v in col]

            state = list(range(16))
            total = 0
            for r in range(rounds):
                for i in range(4):
                    for j in range(4):
                        state[i * 4 + j] = box[state[i * 4 + j] % 256]
                rows = [state[0:4], state[4:8], state[8:12], state[12:16]]
                for i in range(4):
                    rows[i] = rows[i][i:] + rows[i][:i]
                cols = [[rows[i][j] for i in range(4)] for j in range(4)]
                mixed = [mix(c, r) for c in cols]
                for i in range(4):
                    for j in range(4):
                        state[i * 4 + j] = mixed[j][i] & 0xffff
                total += sum(state)
            return total, state

        self.assertEqual(run(4000), model_rounds(4000))
        self.assertEqual(run(7), model_rounds(7))

    def test_global_function_rounds(self):
        self.assertEqual(global_rounds(4000), model_rounds(4000))

    def test_rounds_that_break_and_continue(self):
        def run(rounds):
            acc = []
            t = 0
            for r in range(rounds):
                for i in range(5):
                    t += i * r
                if r % 7 == 3:
                    continue
                word = "r%d" % r
                acc.append(word[-1])
                for i in range(3):
                    t -= i
                if t > 10 ** 12:
                    break
                acc = acc[-5:]
            return t, acc

        t = 0
        acc = []
        for r in range(5000):
            t += 10 * r
            if r % 7 == 3:
                continue
            acc.append(str(r)[-1])
            t -= 3
            acc = acc[-5:]
        self.assertEqual(run(5000), (t, acc))

    def test_rounds_that_raise(self):
        def run(rounds):
            caught = 0
            t = 0
            for r in range(rounds):
                for i in range(6):
                    t += i ^ r
                try:
                    row = [t % 3, 1, 2][r % 4]
                except IndexError:
                    caught += 1
                    row = -1
                for i in range(4):
                    t += row
            return t, caught

        t = 0
        caught = 0
        for r in range(4000):
            t += sum(i ^ r for i in range(6))
            if r % 4 == 3:
                caught += 1
                row = -1
            else:
                row = [t % 3, 1, 2][r % 4]
            t += 4 * row
        self.assertEqual(run(4000), (t, caught))

    def test_float_rounds(self):
        def run(rounds):
            xs = [0.5 * i for i in range(8)]
            total = 0.0
            for r in range(rounds):
                for i in range(8):
                    xs[i] = xs[i] * 0.5 + i
                head = xs[:3]
                label = "%d" % r
                for i in range(3):
                    total += head[i] + len(label)
            return total, xs

        xs = [0.5 * i for i in range(8)]
        total = 0.0
        for r in range(3000):
            xs = [x * 0.5 + i for i, x in enumerate(xs)]
            for v in xs[:3]:
                total += v + len(str(r))
        self.assertEqual(run(3000), (total, xs))

    def test_long_and_short_inner_loops(self):
        def run(rounds):
            t = 0
            for r in range(rounds):
                n = 3 if r % 50 else 400
                for i in range(n):
                    t += i & r
                key = (r, str(r))
                t += len(key[1])
            return t

        want = 0
        for r in range(3000):
            n = 3 if r % 50 else 400
            want += sum(i & r for i in range(n)) + len(str(r))
        self.assertEqual(run(3000), want)


BOX = [(i * 7 + 3) % 251 for i in range(256)]


def g_mix(col, r):
    s = 0
    for v in col:
        s ^= v
    return [(v * 2) ^ s ^ (r & 0xff) for v in col]


def global_rounds(rounds):
    state = list(range(16))
    total = 0
    for r in range(rounds):
        for i in range(4):
            for j in range(4):
                state[i * 4 + j] = BOX[state[i * 4 + j] % 256]
        rows = [state[0:4], state[4:8], state[8:12], state[12:16]]
        for i in range(4):
            rows[i] = rows[i][i:] + rows[i][:i]
        cols = [[rows[i][j] for i in range(4)] for j in range(4)]
        mixed = [g_mix(c, r) for c in cols]
        for i in range(4):
            for j in range(4):
                state[i * 4 + j] = mixed[j][i] & 0xffff
        total += sum(state)
    return total, state


if __name__ == "__main__":
    unittest.main()
