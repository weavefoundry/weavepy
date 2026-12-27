"""Windows ``nt`` OS interface — thin wrapper over WeavePy's ``os`` module.

CPython exposes the low-level Windows syscalls in the ``nt`` builtin and
re-exports them through ``os`` on Windows hosts. WeavePy keeps the bulk of the
implementation inside the Rust-backed ``os`` module and ships this frozen
Python shim so that ``import nt`` works for code (notably ``shutil`` and
``_colorize``) that imports it whenever ``os.name == 'nt'``. It mirrors the
``posix`` shim used on POSIX hosts.
"""

# The native surface under its internal alias, *not* `import os`: a
# fresh source import of `os.py` runs `from nt import *` while the
# `os` entry in sys.modules is still half-initialized.
import _weave_posix as _os
import sys as _sys

# CPython only builds the ``nt`` module on Windows; on POSIX hosts
# ``import nt`` must fail so `os.name` probes and test gates (e.g.
# test_ntpath's `@unittest.skipUnless(nt, ...)`) take the POSIX branch.
if not _sys.platform.startswith("win"):
    raise ModuleNotFoundError("No module named 'nt'")

# Re-export every public name the underlying ``os`` module advertises so that
# code written against CPython's ``nt`` finds what it expects.
_names = []
for _name in dir(_os):
    if _name.startswith("_"):
        continue
    globals()[_name] = getattr(_os, _name)
    _names.append(_name)

# `os.py` re-imports `_exit` explicitly (`from nt import _exit`); the
# underscore loop above skipped it.
_exit = _os._exit
# 3.14: `_pyrepl`'s console polls `posix._is_inputhook_installed()` /
# `nt._is_inputhook_installed()` for `PyOS_InputHook`.
_is_inputhook_installed = _os._is_inputhook_installed

# The importlib bootstrap (`import nt as _os` → `_os._path_splitroot(...)`
# in `_path_join`/`_path_isabs`), `ntpath`'s fast paths, and
# `shutil.disk_usage` call CPython's private NT helpers directly on this
# module; the underscore loop above skipped them, so re-export whichever
# ones the native module provides.
for _name in (
    "_path_splitroot",
    "_path_splitroot_ex",
    "_getfullpathname",
    "_getfinalpathname",
    "_getvolumepathname",
    "_getdiskusage",
    "_add_dll_directory",
    "_remove_dll_directory",
    "_LOAD_LIBRARY_SEARCH_DEFAULT_DIRS",
    "_LOAD_LIBRARY_SEARCH_APPLICATION_DIR",
    "_LOAD_LIBRARY_SEARCH_SYSTEM32",
    "_LOAD_LIBRARY_SEARCH_USER_DIRS",
    "_LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR",
):
    if hasattr(_os, _name):
        globals()[_name] = getattr(_os, _name)


# Access-mode constants (also exposed by ``os``; kept here so ``from nt import
# *`` matches CPython's ``nt``).
F_OK = getattr(_os, "F_OK", 0)
R_OK = getattr(_os, "R_OK", 4)
W_OK = getattr(_os, "W_OK", 2)
X_OK = getattr(_os, "X_OK", 1)

# Spawn-mode constants from CPython's ``nt``.
P_WAIT = 0
P_NOWAIT = 1
P_NOWAITO = 1
P_OVERLAY = 2
P_DETACH = 4

environ = _os.environ
sep = _os.sep
altsep = getattr(_os, "altsep", "/")
linesep = _os.linesep
pathsep = _os.pathsep
defpath = getattr(_os, "defpath", ".;C:\\bin")
devnull = getattr(_os, "devnull", "nul")


# Private helpers a few Windows stdlib modules probe for. Their call sites are
# guarded (``shutil.disk_usage`` / ``_colorize``) and unexercised by this
# build, so provide best-effort stubs that keep ``import nt`` and the common
# attribute lookups working.
def _supports_virtual_terminal():
    return False


if "_getdiskusage" not in globals():
    def _getdiskusage(path):
        raise OSError(
            "nt._getdiskusage is not implemented on this build of WeavePy"
        )


def getenv(key, default=None):
    if isinstance(key, (bytes, bytearray)):
        key = key.decode()
    return _os.environ.get(key, default)


__all__ = sorted(set(_names) | {
    "F_OK", "R_OK", "W_OK", "X_OK",
    "P_WAIT", "P_NOWAIT", "P_NOWAITO", "P_OVERLAY", "P_DETACH",
    "environ", "sep", "altsep", "linesep", "pathsep", "defpath", "devnull",
})


_sys.modules.setdefault("nt", _sys.modules[__name__])
