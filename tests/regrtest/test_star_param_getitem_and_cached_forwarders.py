"""A class's `__getitem__` that takes `*args`, `**kwargs` or keyword-only
parameters, called by subscripts many times over (as typing's cached
`List[int]` forwarder is), binds the container and key as a positional
call does, in every tier; a forwarder's `cached(*args, **kwds)` of a
`functools.lru_cache` wrapper counts its hits and misses as CPython's
does."""

import functools
import unittest

N = 3000


class StarAll:
    def __getitem__(*args, **kwds):
        return (args, kwds)


class SelfStar:
    def __getitem__(self, *rest):
        return (type(self).__name__, rest)


class KeyVarkw:
    def __getitem__(self, key, **kw):
        return (key, kw)


class KwonlyDefault:
    def __getitem__(self, key, *, scale=10):
        return key * scale


class KwonlyRequired:
    def __getitem__(self, key, *, scale):
        return key * scale


class ThreeWithDefault:
    def __getitem__(self, key, extra=5, *args):
        return key + extra + len(args)


def _cached(func):
    cached = functools.lru_cache()(func)

    @functools.wraps(func)
    def inner(*args, **kwds):
        try:
            return cached(*args, **kwds)
        except TypeError:
            pass
        return func(*args, **kwds)

    return inner


class Cached:
    calls = 0

    @_cached
    def __getitem__(self, params):
        Cached.calls += 1
        if not isinstance(params, tuple):
            params = (params,)
        return ("alias", params)


class Raises:
    def __getitem__(*args):
        raise KeyError(args[1])


class Cell:
    def __getitem__(*args, **kwds):
        def get():
            return args[1]

        return get()


class StarParamGetitemTests(unittest.TestCase):
    def test_star_all(self):
        s = StarAll()
        out = [s[i] for i in range(N)]
        self.assertEqual(out[0], ((s, 0), {}))
        self.assertEqual(out[-1], ((s, N - 1), {}))
        self.assertTrue(all(a[0][0] is s and a[1] == {} for a in out))

    def test_varkw_dict_is_fresh(self):
        s = StarAll()
        seen = []
        for i in range(N):
            args, kwds = s[i]
            kwds["x"] = i
            seen.append(kwds)
        self.assertEqual(seen[5], {"x": 5})
        self.assertEqual(len({id(d) for d in seen[-3:]}), 3)

    def test_self_star(self):
        o = SelfStar()
        total = 0
        for i in range(N):
            name, rest = o[i]
            total += rest[0]
        self.assertEqual(name, "SelfStar")
        self.assertEqual(total, N * (N - 1) // 2)

    def test_key_varkw(self):
        o = KeyVarkw()
        out = [o["k%d" % (i % 3)] for i in range(N)]
        self.assertEqual(out[4], ("k1", {}))

    def test_kwonly_default(self):
        o = KwonlyDefault()
        self.assertEqual(sum(o[i] for i in range(N)), 10 * N * (N - 1) // 2)

    def test_kwonly_required_raises(self):
        o = KwonlyRequired()
        for i in range(N // 10):
            with self.assertRaises(TypeError):
                o[i]

    def test_three_with_default(self):
        o = ThreeWithDefault()
        self.assertEqual([o[i] for i in range(N)][-1], N - 1 + 5)

    def test_cached_forwarder(self):
        c = Cached()
        Cached.calls = 0
        keys = [int, str, (int, str), float]
        out = [c[keys[i % 4]] for i in range(N)]
        self.assertEqual(out[0], ("alias", (int,)))
        self.assertEqual(out[2], ("alias", (int, str)))
        self.assertIs(out[4], out[0])
        self.assertEqual(Cached.calls, 4)

    def test_cached_forwarder_unhashable(self):
        c = Cached()
        out = [c[[i]] for i in range(N // 10)]
        self.assertEqual(out[7], ("alias", ([7],)))

    def test_raises(self):
        r = Raises()
        caught = 0
        for i in range(N):
            try:
                r[i]
            except KeyError as e:
                caught += e.args[0] == i
        self.assertEqual(caught, N)

    def test_closure_over_args(self):
        c = Cell()
        self.assertEqual([c[i] for i in range(N)][-1], N - 1)

    def test_class_change_midway(self):
        class K:
            def __getitem__(*args):
                return "star"

        k = K()
        out = []
        for i in range(N):
            if i == N // 2:
                K.__getitem__ = lambda self, key: "plain"
            out.append(k[i])
        self.assertEqual(out[N // 2 - 1], "star")
        self.assertEqual(out[N // 2], "plain")
        self.assertEqual(out[-1], "plain")


def _plain(a, b=0):
    return (a, b)


class LruForwarderTests(unittest.TestCase):
    def make(self):
        cached = functools.lru_cache()(_plain)

        def fwd(*args, **kwds):
            return cached(*args, **kwds)

        def fwd_try(*args, **kwds):
            try:
                return cached(*args, **kwds)
            except TypeError:
                pass
            return "unhashable"

        return cached, fwd, fwd_try

    def test_hits_and_misses(self):
        cached, fwd, _ = self.make()
        out = [fwd(i % 7) for i in range(N)]
        self.assertEqual(out[9], (2, 0))
        info = cached.cache_info()
        self.assertEqual((info.hits, info.misses), (N - 7, 7))

    def test_keywords_are_their_own_keys(self):
        cached, fwd, _ = self.make()
        out = [fwd(1, b=i % 3) for i in range(N)]
        self.assertEqual(out[5], (1, 2))
        out = [fwd(1) for i in range(N)]
        self.assertEqual(out[-1], (1, 0))
        info = cached.cache_info()
        self.assertEqual((info.hits, info.misses), (2 * N - 4, 4))

    def test_unhashable_falls_through(self):
        cached, _, fwd_try = self.make()
        out = [fwd_try([i]) for i in range(N // 10)]
        self.assertEqual(out[3], "unhashable")
        out = [fwd_try(i % 2) for i in range(N)]
        self.assertEqual(out[-1], (1, 0))
        info = cached.cache_info()
        self.assertEqual((info.hits, info.misses), (N - 2, 2))

    def test_star_of_a_list(self):
        cached, _, _ = self.make()
        args = [3, 4]
        out = [cached(*args, **{}) for i in range(N)]
        self.assertEqual(out[-1], (3, 4))
        self.assertEqual(cached.cache_info().hits, N - 1)

    def test_cache_clear_midway(self):
        cached, fwd, _ = self.make()
        for i in range(N):
            if i == N // 2:
                cached.cache_clear()
            fwd(i % 5)
        info = cached.cache_info()
        self.assertEqual((info.hits, info.misses), (N // 2 - 5, 5))


if __name__ == "__main__":
    unittest.main()
