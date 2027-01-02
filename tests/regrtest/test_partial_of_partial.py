"""functools.partial over another partial merges the two."""
import functools
import unittest


def shown(*args, **kwargs):
    return args, kwargs


class Sub(functools.partial):
    pass


class PartialOfPartial(unittest.TestCase):
    def test_merged(self):
        for _ in range(300):
            p = functools.partial(functools.partial(shown, 1, a=1), 2, b=2)
            self.assertIs(p.func, shown)
            self.assertEqual(p.args, (1, 2))
            self.assertEqual(p.keywords, {"a": 1, "b": 2})
            self.assertEqual(p(3, a=5), ((1, 2, 3), {"a": 5, "b": 2}))
        q = functools.partial(p)
        self.assertEqual((q.func, q.args, q.keywords),
                         (shown, (1, 2), {"a": 1, "b": 2}))
        self.assertIsNot(q.keywords, p.keywords)

    def test_order_of_keywords(self):
        p = functools.partial(functools.partial(shown, a=1, b=2), c=3, a=4)
        self.assertEqual(list(p.keywords.items()),
                         [("a", 4), ("b", 2), ("c", 3)])

    def test_the_inner_one_is_untouched(self):
        inner = functools.partial(shown, 1, a=1)
        functools.partial(inner, 2, a=2)
        self.assertEqual(inner(), ((1,), {"a": 1}))

    def test_subclasses(self):
        p = functools.partial(Sub(shown, 1), 2)
        self.assertEqual(p(), ((1, 2), {}))
        p = Sub(functools.partial(shown, 1), 2)
        self.assertIs(type(p), Sub)
        self.assertEqual(p(), ((1, 2), {}))

    def test_with_attributes(self):
        inner = functools.partial(shown, 1)
        inner.note = "x"
        p = functools.partial(inner, 2)
        self.assertEqual(p(), ((1, 2), {}))
        self.assertEqual(p.func(5), ((5,), {}) if p.func is shown
                         else ((1, 5), {}))

    @unittest.skipUnless(hasattr(functools, "Placeholder"), "3.14")
    def test_placeholders(self):
        _ = functools.Placeholder
        inner = functools.partial(shown, _, 2, _, 4)
        p = functools.partial(inner, 1)
        self.assertEqual(p(3), ((1, 2, 3, 4), {}))
        p = functools.partial(inner, 1, 3, 5)
        self.assertEqual(p(), ((1, 2, 3, 4, 5), {}))
        with self.assertRaises(TypeError):
            functools.partial(inner, 1, _)


if __name__ == "__main__":
    unittest.main()
