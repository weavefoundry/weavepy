"""Where the directories of PYTHONPATH go in sys.path."""

import os
import subprocess
import sys
import tempfile
import unittest

PROGRAM = """
import sys, os
names = [os.path.basename(os.path.normpath(p)) for p in sys.path]
library = os.path.dirname(os.__file__)
at = [i for i, p in enumerate(sys.path) if p == library]
print(names.index("first") < names.index("second") < at[0])
import colorsys, wave
print(colorsys.mine, hasattr(wave, "mine"))
import importlib.util
print(os.path.basename(os.path.dirname(os.path.dirname(
    importlib.util.find_spec("packaging").origin))))
"""


class Order(unittest.TestCase):
    def test_before_the_library(self):
        with tempfile.TemporaryDirectory() as root:
            dirs = [os.path.join(root, name) for name in ("first", "second")]
            os.makedirs(os.path.join(dirs[1], "packaging"))
            os.mkdir(dirs[0])
            for i, d in enumerate(dirs):
                with open(os.path.join(d, "colorsys.py"), "w") as f:
                    f.write(f"mine = {i}\n")
            with open(os.path.join(dirs[1], "packaging", "__init__.py"), "w"):
                pass
            env = dict(os.environ, PYTHONPATH=os.pathsep.join(dirs))
            out = subprocess.run(
                [sys.executable, "-c", PROGRAM], env=env,
                capture_output=True, text=True,
            )
            self.assertEqual(out.stderr, "")
            self.assertEqual(
                out.stdout.split(), ["True", "0", "False", "second"]
            )
            # The test runner's own library comes after the interpreter's
            # (CPython has no such variable).
            if sys.implementation.name == "weavepy":
                env = dict(env, WEAVEPY_CPYTHON_LIB=dirs[1])
                env["PYTHONPATH"] = dirs[0]
                out = subprocess.run(
                    [sys.executable, "-c",
                     "import os, sys;"
                     "print([p for p in sys.path if os.path.basename(p) in"
                     " ('first', 'second') or p == os.path.dirname("
                     "os.__file__)].index(%r))" % dirs[1]], env=env,
                    capture_output=True, text=True,
                )
                self.assertEqual(out.stdout.split(), ["2"], out.stderr)
            # Isolated, it has no part in it.
            out = subprocess.run(
                [sys.executable, "-I", "-c", "import colorsys as c;"
                 "print(hasattr(c, 'mine'))"], env=env,
                capture_output=True, text=True,
            )
            self.assertEqual(out.stdout.split(), ["False"], out.stderr)


if __name__ == "__main__":
    unittest.main()
