#!/usr/bin/env python3
"""Dump the AT-SPI tree of every application on this session's accessibility bus.

Prints one JSON document: the applications under the registry root, each with
its nodes (role, name, description, states, id, children). It talks to the
accessibility bus found through the private session bus, so it refuses to run
unless DBUS_SESSION_BUS_ADDRESS points inside XDG_RUNTIME_DIR.
"""

import json
import os
import sys

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi  # noqa: E402


def node(accessible, depth: int) -> dict:
    states = accessible.get_state_set()
    names = [state.value_nick for state in states.get_states()]
    out = {
        "role": accessible.get_role_name(),
        "name": accessible.get_name(),
        "description": accessible.get_description(),
        "id": accessible.get_accessible_id(),
        "states": names,
        "children": [],
    }
    if depth > 0:
        for index in range(accessible.get_child_count()):
            child = accessible.get_child_at_index(index)
            if child is not None:
                out["children"].append(node(child, depth - 1))
    return out


def main() -> int:
    runtime = os.environ.get("XDG_RUNTIME_DIR", "")
    bus = os.environ.get("DBUS_SESSION_BUS_ADDRESS", "")
    if not runtime or not bus.startswith(f"unix:path={runtime}/"):
        print("refusing: the session bus is not private to this run", file=sys.stderr)
        return 2
    Atspi.init()
    desktop = Atspi.get_desktop(0)
    wanted = sys.argv[1] if len(sys.argv) > 1 else ""
    apps = []
    for index in range(desktop.get_child_count()):
        app = desktop.get_child_at_index(index)
        if app is not None and wanted in (app.get_name() or ""):
            apps.append(node(app, 12))
    print(json.dumps({"applications": apps, "total_applications": desktop.get_child_count()}, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    sys.exit(main())
