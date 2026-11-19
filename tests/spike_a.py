"""Load the spike A scripts as modules, so their logic is imported and measured.

The scripts live in a directory whose name is not a valid package name, so they
are loaded by path and registered in ``sys.modules`` before they run (dataclasses
resolve their annotations there).
"""

import importlib.util
import sys
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parents[1] / "spikes/a-windows-input/scripts"


def load(name):
    if name in sys.modules:
        return sys.modules[name]
    spec = importlib.util.spec_from_file_location(name, SCRIPTS / f"{name}.py")
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module
