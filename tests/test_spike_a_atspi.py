"""The AT-SPI tree collector, driven by fake accessibles (no PyGObject needed)."""

import json
from types import SimpleNamespace

from tests.spike_a import load

atspi = load("atspi_dump")


class Fake:
    def __init__(self, role, name, children=(), states=("enabled",), description="", ident=""):
        self.role, self.name, self.children = role, name, list(children)
        self.states, self.description, self.ident = states, description, ident

    def get_role_name(self):
        return self.role

    def get_name(self):
        return self.name

    def get_description(self):
        return self.description

    def get_accessible_id(self):
        return self.ident

    def get_state_set(self):
        return SimpleNamespace(get_states=lambda: [SimpleNamespace(value_nick=s) for s in self.states])

    def get_child_count(self):
        return len(self.children)

    def get_child_at_index(self, index):
        return self.children[index]


def sample_tree():
    image = Fake("image", "page 1 of 3, sample.cbz", states=("showing",))
    frame = Fake("frame", "Reader", [image], ident="reader")
    return Fake("application", "spike-a", [frame, None])


def test_a_node_records_role_name_states_and_children_and_skips_missing_children():
    tree = atspi.node(sample_tree(), 5)
    assert tree["role"] == "application" and tree["children"][0]["id"] == "reader"
    assert tree["children"][0]["children"][0] == {
        "role": "image",
        "name": "page 1 of 3, sample.cbz",
        "description": "",
        "id": "",
        "states": ["showing"],
        "children": [],
    }
    assert len(tree["children"]) == 1


def test_the_walk_stops_at_the_depth_limit():
    tree = atspi.node(sample_tree(), 1)
    assert tree["children"][0]["children"] == []


def test_collect_keeps_only_matching_applications_and_counts_them_all():
    other = Fake("application", "other")
    nameless = Fake("application", None)
    desktop = Fake("desktop", "main", [sample_tree(), other, nameless, None])
    result = atspi.collect(desktop, "spike")
    assert [app["name"] for app in result["applications"]] == ["spike-a"]
    assert result["total_applications"] == 4
    assert len(atspi.collect(desktop, "")["applications"]) == 3


def test_only_a_bus_inside_the_runtime_dir_is_private():
    assert atspi.private_bus({"XDG_RUNTIME_DIR": "/rt", "DBUS_SESSION_BUS_ADDRESS": "unix:path=/rt/bus"})
    assert not atspi.private_bus({"XDG_RUNTIME_DIR": "/rt", "DBUS_SESSION_BUS_ADDRESS": "unix:path=/run/user/1000/bus"})
    assert not atspi.private_bus({"DBUS_SESSION_BUS_ADDRESS": "unix:path=/bus"})
    assert not atspi.private_bus({})


def test_main_refuses_a_shared_bus_and_prints_the_tree_for_a_private_one(capsys):
    shared = {"XDG_RUNTIME_DIR": "/rt", "DBUS_SESSION_BUS_ADDRESS": "unix:path=/run/user/1000/bus"}
    assert atspi.main(["spike"], shared, desktop_factory=lambda: (_ for _ in ()).throw(AssertionError)) == 2
    assert "not private" in capsys.readouterr().err
    private = {"XDG_RUNTIME_DIR": "/rt", "DBUS_SESSION_BUS_ADDRESS": "unix:path=/rt/bus"}
    desktop = Fake("desktop", "main", [sample_tree()])
    assert atspi.main(["spike"], private, desktop_factory=lambda: desktop) == 0
    printed = json.loads(capsys.readouterr().out)
    assert printed["applications"][0]["name"] == "spike-a"
    assert atspi.main([], private, desktop_factory=lambda: desktop) == 0


def test_open_desktop_initialises_libatspi_and_returns_the_first_desktop(monkeypatch):
    calls = []
    desktop = object()
    fake_atspi = SimpleNamespace(
        init=lambda: calls.append("init"), get_desktop=lambda index: calls.append(("desktop", index)) or desktop
    )
    fake_gi = SimpleNamespace(require_version=lambda name, version: calls.append((name, version)))
    fake_repository = SimpleNamespace(Atspi=fake_atspi)
    fake_gi.repository = fake_repository
    monkeypatch.setitem(atspi.sys.modules, "gi", fake_gi)
    monkeypatch.setitem(atspi.sys.modules, "gi.repository", fake_repository)
    assert atspi.open_desktop() is desktop
    assert calls == [("Atspi", "2.0"), "init", ("desktop", 0)]
