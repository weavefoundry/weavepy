"""Methods of a mappingproxy over a dict, an OrderedDict or another
mapping, called many times from one site.

Every proxy shares one method object per name, which calls the wrapped
mapping's own method; the results must follow each proxy's mapping.
"""

import collections
import inspect
import types
import unittest

N = 2000


class M(collections.abc.Mapping):
    def __init__(self, d):
        self.d = d

    def __getitem__(self, k):
        return self.d[k]

    def __iter__(self):
        return iter(self.d)

    def __len__(self):
        return len(self.d)

    def values(self):
        return ["custom"]


class MappingproxyMethodsTest(unittest.TestCase):
    def test_sites_over_mixed_mappings(self):
        proxies = [
            types.MappingProxyType({"a": 1, "b": 2}),
            types.MappingProxyType(collections.OrderedDict(b=2, a=1)),
            types.MappingProxyType(M({"z": 26})),
            types.MappingProxyType(collections.OrderedDict(c=3)),
        ]
        out = None
        for _ in range(N // 4):
            out = []
            for p in proxies:
                out.append((list(p.keys()), list(p.values()), list(p.items()),
                            p.get("a"), len(p)))
        self.assertEqual(out, [
            (["a", "b"], [1, 2], [("a", 1), ("b", 2)], 1, 2),
            (["b", "a"], [2, 1], [("b", 2), ("a", 1)], 1, 2),
            (["z"], ["custom"], [("z", 26)], None, 1),
            (["c"], [3], [("c", 3)], None, 1),
        ])

    def test_mapping_changes_seen(self):
        od = collections.OrderedDict(a=1)
        p = types.MappingProxyType(od)
        for i in range(N):
            if i == N // 2:
                od["b"] = 2
            v = list(p.values())
        self.assertEqual(v, [1, 2])
        od.move_to_end("a")
        self.assertEqual(list(p.keys()), ["b", "a"])

    def test_instance_shadowing(self):
        class OD(collections.OrderedDict):
            pass

        od = OD(a=1)
        p = types.MappingProxyType(od)
        for _ in range(N):
            r = list(p.values())
        self.assertEqual(r, [1])
        OD.values = lambda self: ["patched"]
        self.assertEqual(p.values(), ["patched"])
        del OD.values
        self.assertEqual(list(p.values()), [1])
        self.assertEqual(p.copy(), {"a": 1})

    def test_bound_methods(self):
        p = types.MappingProxyType({"a": 1})
        q = types.MappingProxyType(collections.OrderedDict(x=9))
        self.assertEqual(p.values, p.values)
        self.assertNotEqual(p.values, q.values)
        self.assertIs(p.values.__self__, p)
        self.assertEqual(list(q.values.__call__()), [9])

    def test_signature_parameters(self):
        sig = inspect.signature(lambda a, b=2, *, c: None)
        for _ in range(N // 4):
            names = [p.name for p in sig.parameters.values()]
        self.assertEqual(names, ["a", "b", "c"])


if __name__ == "__main__":
    unittest.main()
