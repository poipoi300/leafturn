#!/usr/bin/env python3
"""Dump the AT-SPI tree of every application on this session's accessibility bus.

Prints one JSON document: the applications under the registry root, each with
its nodes (role, name, description, states, id, children). It talks to the
accessibility bus found through the private session bus, so it refuses to run
unless DBUS_SESSION_BUS_ADDRESS points inside XDG_RUNTIME_DIR.

The tree walk uses only the accessible's own methods, so tests drive it with
fakes; PyGObject and libatspi are imported only when the script runs for real.
"""

import json
import os
import sys

MAX_DEPTH = 12


def node(accessible, depth: int) -> dict:
    out = {
        "role": accessible.get_role_name(),
        "name": accessible.get_name(),
        "description": accessible.get_description(),
        "id": accessible.get_accessible_id(),
        "states": [state.value_nick for state in accessible.get_state_set().get_states()],
        "children": [],
    }
    if depth > 0:
        for index in range(accessible.get_child_count()):
            child = accessible.get_child_at_index(index)
            if child is not None:
                out["children"].append(node(child, depth - 1))
    return out


def collect(desktop, wanted: str) -> dict:
    """The trees of the desktop's applications whose name contains `wanted`."""
    applications = []
    for index in range(desktop.get_child_count()):
        application = desktop.get_child_at_index(index)
        if application is not None and wanted in (application.get_name() or ""):
            applications.append(node(application, MAX_DEPTH))
    return {"applications": applications, "total_applications": desktop.get_child_count()}


def private_bus(environ: dict) -> bool:
    """Whether the session bus is a socket inside this run's runtime dir."""
    runtime = environ.get("XDG_RUNTIME_DIR", "")
    bus = environ.get("DBUS_SESSION_BUS_ADDRESS", "")
    return bool(runtime) and bus.startswith(f"unix:path={runtime}/")


def open_desktop():
    import gi

    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi

    Atspi.init()
    return Atspi.get_desktop(0)


def main(argv: list[str], environ: dict, desktop_factory=open_desktop) -> int:
    if not private_bus(environ):
        print("refusing: the session bus is not private to this run", file=sys.stderr)
        return 2
    wanted = argv[0] if argv else ""
    print(json.dumps(collect(desktop_factory(), wanted), ensure_ascii=False))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:], dict(os.environ)))
