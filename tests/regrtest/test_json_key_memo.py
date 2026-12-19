"""`json.loads` shares one string per distinct object key in a document.

The decoder memoizes keys, as CPython's does: equal keys in one document
are the same object, whether written plainly or with escapes, and every
key hashes and compares like any other string.
"""

import json
import unittest


class JsonKeyMemo(unittest.TestCase):
    def test_repeated_keys_share_one_string(self):
        doc = json.loads('[{"name": 1, "id": 2}, {"name": 3, "id": 4}, {"id": 5}]')
        self.assertIs(list(doc[0])[0], list(doc[1])[0])
        self.assertIs(list(doc[0])[1], list(doc[1])[1])
        self.assertIs(list(doc[1])[1], list(doc[2])[0])
        self.assertEqual(doc, [{"name": 1, "id": 2}, {"name": 3, "id": 4}, {"id": 5}])

    def test_escaped_and_plain_spellings(self):
        doc = json.loads('[{"ab": 1}, {"a\\u0062": 2}, {"\\u00e9t\\u00e9": 3}, {"été": 4}]')
        self.assertEqual([list(d)[0] for d in doc], ["ab", "ab", "été", "été"])
        self.assertEqual(doc[1]["ab"], 2)
        self.assertEqual(doc[3]["été"], 4)

    def test_keys_hash_like_strings(self):
        keys = ["k%d" % i for i in range(500)] + ["", "x" * 100, "中文", "\U0001f600"]
        text = json.dumps([{k: i} for i, k in enumerate(keys)] + [dict.fromkeys(keys, 0)])
        doc = json.loads(text)
        for i, k in enumerate(keys):
            self.assertEqual(doc[i], {k: i})
            self.assertEqual(hash(list(doc[i])[0]), hash(k))
            self.assertIn(k, doc[-1])
        self.assertEqual(len(doc[-1]), len(keys))
        self.assertEqual(set(doc[-1]), set(keys))

    def test_duplicate_keys_keep_the_last_value(self):
        self.assertEqual(json.loads('{"a": 1, "b": 2, "a": 3}'), {"a": 3, "b": 2})

    def test_separate_documents(self):
        for i in range(200):
            d = json.loads('{"x%d": %d, "y": [%d]}' % (i % 7, i, i))
            self.assertEqual(d, {"x%d" % (i % 7): i, "y": [i]})


if __name__ == "__main__":
    unittest.main()
