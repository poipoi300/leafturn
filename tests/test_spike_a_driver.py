import os
import socket
import subprocess
import sys
from pathlib import Path
from tempfile import TemporaryDirectory

import pytest

from tests.spike_a import load

# wl_input is a Wayland client and its tests use Linux and Unix calls (memfd_create,
# getuid, mkfifo). The lanes' coverage is merged, so the Linux lane covers it.
if sys.platform != "linux":
    pytest.skip("the spike A input driver runs only on Linux", allow_module_level=True)

wl = load("wl_input")


def test_a_message_header_packs_object_size_and_opcode():
    assert wl.encode_message(7, 3, b"\x01\x00\x00\x00") == bytes.fromhex("07000000 0300 0c00 01000000")


def test_strings_are_nul_terminated_and_padded_to_four_bytes():
    assert wl.enc_string("ab") == bytes.fromhex("03000000") + b"ab\0\0"
    assert wl.enc_string("abc") == bytes.fromhex("04000000") + b"abc\0"
    assert wl.enc_string("日") == bytes.fromhex("04000000") + "日".encode() + b"\0"


def test_strings_round_trip_through_decode():
    payload = wl.enc_string("zwp_input_method_v2") + wl.enc_uint(5)
    text, offset = wl.dec_string(payload)
    assert text == "zwp_input_method_v2"
    assert wl.dec_uint(payload, offset)[0] == 5


def test_fixed_point_has_eight_fractional_bits():
    assert wl.enc_fixed(1.0) == bytes.fromhex("00010000")
    assert wl.enc_fixed(-0.5) == bytes.fromhex("80ffffff")


def test_a_stream_splits_into_messages_and_keeps_the_partial_tail():
    first = wl.encode_message(2, 0, wl.enc_uint(9))
    second = wl.encode_message(3, 1)
    messages, rest = wl.decode_messages(first + second + second[:5])
    assert messages == [(2, 0, wl.enc_uint(9)), (3, 1, b"")]
    assert rest == second[:5]


def test_a_truncated_header_is_kept_for_the_next_read():
    assert wl.decode_messages(b"\x01\x00\x00") == ([], b"\x01\x00\x00")


def test_chords_split_modifiers_from_the_key():
    assert wl.parse_chord("Ctrl+Shift+Right") == (["ctrl", "shift"], "right")
    assert wl.parse_chord("F6") == ([], "f6")


@pytest.mark.parametrize("text", ["Hyper+a", "ctrl+nonsense", ""])
def test_unpressable_chords_are_rejected(text):
    with pytest.raises(ValueError):
        wl.parse_chord(text)


def test_typing_plans_mark_shifted_characters():
    assert wl.type_plan("aB !") == [(False, "a"), (True, "b"), (False, "space"), (True, "1")]


def test_typing_non_ascii_text_points_to_the_input_method():
    with pytest.raises(ValueError, match="ime commit"):
        wl.type_plan("日本")


def test_keycodes_follow_the_us_evdev_layout():
    assert (wl.KEYCODES["q"], wl.KEYCODES["a"], wl.KEYCODES["z"], wl.KEYCODES["1"]) == (16, 30, 44, 2)


def test_the_guard_refuses_the_users_own_runtime_dir(monkeypatch):
    uid = os.getuid()
    monkeypatch.setattr(os.path, "realpath", lambda path: f"/run/user/{uid}")
    with pytest.raises(SystemExit, match="own runtime dir"):
        wl.check_private_runtime_dir({"XDG_RUNTIME_DIR": "/x", "WAYLAND_DISPLAY": "w"}, uid)


def test_the_guard_needs_both_variables():
    with pytest.raises(SystemExit, match="must both be set"):
        wl.check_private_runtime_dir({}, 1000)


def test_the_guard_refuses_a_group_readable_directory(tmp_path):
    tmp_path.chmod(0o755)
    with pytest.raises(SystemExit, match="private"):
        wl.check_private_runtime_dir(
            {"XDG_RUNTIME_DIR": str(tmp_path), "WAYLAND_DISPLAY": "w"}, os.getuid()
        )


@pytest.fixture
def socket_dir():
    # Keep bound paths within macOS's 104-byte sun_path even when TMPDIR is long.
    with TemporaryDirectory(dir="/tmp") as directory:
        yield Path(directory)


def listening_socket(path):
    server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    server.bind(str(path))
    return server


def test_the_guard_returns_the_socket_path_for_a_private_directory(socket_dir):
    server = listening_socket(socket_dir / "wayland-9")
    path = wl.check_private_runtime_dir(
        {"XDG_RUNTIME_DIR": str(socket_dir), "WAYLAND_DISPLAY": "wayland-9"}, os.getuid()
    )
    server.close()
    assert path == str(socket_dir / "wayland-9")


def test_the_guard_reports_a_missing_socket(tmp_path):
    tmp_path.chmod(0o700)
    with pytest.raises(SystemExit, match="no Wayland socket"):
        wl.check_private_runtime_dir(
            {"XDG_RUNTIME_DIR": str(tmp_path), "WAYLAND_DISPLAY": "wayland-9"}, os.getuid()
        )


def test_the_guard_refuses_a_regular_file_in_place_of_a_socket(tmp_path):
    tmp_path.chmod(0o700)
    (tmp_path / "wayland-9").touch()
    with pytest.raises(SystemExit, match="not a socket"):
        wl.check_private_runtime_dir(
            {"XDG_RUNTIME_DIR": str(tmp_path), "WAYLAND_DISPLAY": "wayland-9"}, os.getuid()
        )


@pytest.mark.parametrize("display", ["../outside", "/run/user/1/wayland-0", "sub/wayland-0", ".."])
def test_the_guard_refuses_a_display_that_names_a_path(tmp_path, display):
    tmp_path.chmod(0o700)
    with pytest.raises(SystemExit, match="socket name"):
        wl.check_private_runtime_dir(
            {"XDG_RUNTIME_DIR": str(tmp_path), "WAYLAND_DISPLAY": display}, os.getuid()
        )


def test_the_guard_refuses_a_symlink_to_a_socket_outside_the_runtime_dir(socket_dir):
    outside = socket_dir / "outside"
    outside.mkdir()
    server = listening_socket(outside / "real")
    runtime = socket_dir / "runtime"
    runtime.mkdir(mode=0o700)
    (runtime / "wayland-9").symlink_to(outside / "real")
    with pytest.raises(SystemExit, match="outside the private runtime dir"):
        wl.check_private_runtime_dir(
            {"XDG_RUNTIME_DIR": str(runtime), "WAYLAND_DISPLAY": "wayland-9"}, os.getuid()
        )
    server.close()


def make_client():
    ours, theirs = socket.socketpair()
    client = wl.Client(ours)
    client.ime_id = 7
    return client, theirs


def ime_event(opcode):
    return wl.encode_message(7, opcode)


def test_an_activation_takes_effect_only_at_done_even_when_split_across_reads():
    client, peer = make_client()
    stream = ime_event(0) + ime_event(5)
    peer.sendall(stream[:5])
    client.pump(0.05)
    peer.sendall(stream[5:12])
    client.pump(0.05)
    assert not client.ime_active and client.ime_serial == 0
    peer.sendall(stream[12:])
    client.pump(0.05)
    assert client.ime_active and client.ime_serial == 1


def test_a_deactivation_is_applied_at_the_next_done_and_serials_count_them():
    client, peer = make_client()
    peer.sendall(ime_event(0) + ime_event(5) + ime_event(1))
    client.pump(0.05)
    assert client.ime_active and client.ime_serial == 1
    peer.sendall(ime_event(5))
    client.pump(0.05)
    assert not client.ime_active and client.ime_serial == 2


def test_an_unavailable_input_method_is_a_hard_error():
    client, peer = make_client()
    peer.sendall(ime_event(6))
    with pytest.raises(SystemExit, match="another input method"):
        client.pump(0.05)


def test_a_protocol_error_from_the_compositor_is_raised_with_its_message():
    client, peer = make_client()
    peer.sendall(wl.encode_message(1, 0, wl.enc_uint(3) + wl.enc_uint(2) + wl.enc_string("bad")))
    with pytest.raises(SystemExit, match="error 2: bad"):
        client.pump(0.05)


# --- a fake compositor over a socket pair ------------------------------------

import threading  # noqa: E402

ALL_INTERFACES = {
    "wl_seat": 5,
    "zwp_virtual_keyboard_manager_v1": 1,
    "zwlr_virtual_pointer_manager_v1": 2,
    "zwp_input_method_manager_v2": 1,
}


class FakeCompositor:
    """Answers get_registry and sync like a compositor and records every request."""

    def __init__(self, interfaces):
        self.client_socket, self.server = socket.socketpair()
        self.interfaces = interfaces
        self.requests = []
        self.fds = []
        self.keymaps = []
        threading.Thread(target=self.serve, daemon=True).start()

    def serve(self):
        buffer = b""
        while True:
            try:
                data, fds, _, _ = socket.recv_fds(self.server, 65536, 8)
            except OSError:
                return
            if not data:
                return
            for fd in fds:
                size = os.fstat(fd).st_size
                self.keymaps.append(os.pread(fd, size, 0))
                os.close(fd)
            messages, buffer = wl.decode_messages(buffer + data)
            for message in messages:
                self.requests.append(message)
                self.reply(*message)

    def reply(self, object_id, opcode, payload):
        if object_id == 1 and opcode == 1:
            registry = wl.dec_uint(payload)[0]
            for name, (interface, version) in enumerate(self.interfaces.items(), start=1):
                body = wl.enc_uint(name) + wl.enc_string(interface) + wl.enc_uint(version)
                self.server.sendall(wl.encode_message(registry, 0, body))
        elif object_id == 1 and opcode == 0:
            self.server.sendall(wl.encode_message(wl.dec_uint(payload)[0], 0, wl.enc_uint(0)))

    def send(self, object_id, opcode, payload=b""):
        self.server.sendall(wl.encode_message(object_id, opcode, payload))

    def wait_for(self, count, timeout=2.0):
        import time

        deadline = time.monotonic() + timeout
        while len(self.requests) < count and time.monotonic() < deadline:
            time.sleep(0.01)
        return self.requests

    def close(self):
        self.server.close()
        self.client_socket.close()


@pytest.fixture
def compositor():
    fake = FakeCompositor(dict(ALL_INTERFACES))
    yield fake
    fake.close()


@pytest.fixture
def driver(compositor):
    client = wl.Client(compositor.client_socket)
    return wl.Driver(client, "xkb_keymap { fake };")


def test_binding_a_missing_interface_names_it():
    fake = FakeCompositor({"wl_seat": 1})
    client = wl.Client(fake.client_socket)
    client.list_globals()
    with pytest.raises(SystemExit, match="does not offer zwp_virtual_keyboard_manager_v1"):
        client.bind("zwp_virtual_keyboard_manager_v1", 1)
    fake.close()


def test_list_globals_records_names_and_versions_and_bind_caps_the_version(compositor):
    client = wl.Client(compositor.client_socket)
    client.list_globals()
    assert client.globals["wl_seat"] == (1, 5)
    seat = client.bind("wl_seat", 9)
    requests = compositor.wait_for(3)
    registry_bind = requests[-1]
    assert registry_bind[1] == 0
    payload = registry_bind[2]
    name, offset = wl.dec_uint(payload)
    interface, offset = wl.dec_string(payload, offset)
    version, offset = wl.dec_uint(payload, offset)
    assert (name, interface, version, wl.dec_uint(payload, offset)[0]) == (1, "wl_seat", 5, seat)


def test_driver_binds_every_protocol_and_hands_over_the_keymap(driver, compositor):
    compositor.wait_for(9)
    assert compositor.keymaps == [b"xkb_keymap { fake };\0"]
    binds = [
        wl.dec_string(payload, 4)[0]
        for obj, op, payload in compositor.requests
        if obj == driver.client.registry and op == 0
    ]
    assert binds == [
        "wl_seat",
        "zwp_virtual_keyboard_manager_v1",
        "zwlr_virtual_pointer_manager_v1",
        "zwp_input_method_manager_v2",
    ]
    assert driver.ime_available
    assert len({driver.seat, driver.keyboard, driver.pointer, driver.client.ime_id}) == 4


def test_driver_without_the_input_method_protocol_says_so():
    fake = FakeCompositor({k: v for k, v in ALL_INTERFACES.items() if "input_method" not in k})
    drv = wl.Driver(wl.Client(fake.client_socket), "k")
    assert not drv.ime_available
    assert wl.run_command(drv, "ime wait") == "error: no input-method protocol"
    fake.close()


def sent(compositor, driver, object_name, minimum):
    compositor.wait_for(minimum)
    target = getattr(driver, object_name)
    return [(op, payload) for obj, op, payload in compositor.requests if obj == target]


def test_a_chord_sets_modifiers_presses_the_key_and_releases_everything(driver, compositor):
    driver.press_chord("Ctrl+Shift+Right")
    requests = sent(compositor, driver, "keyboard", 20)
    ops = [op for op, _ in requests]
    # keymap, modifiers, ctrl down, shift down, key down, key up, shift up, ctrl up, modifiers
    assert ops == [0, 2, 1, 1, 1, 1, 1, 1, 2]
    assert wl.dec_uint(requests[1][1])[0] == 4 | 1
    keys = [wl.dec_uint(payload, 4)[0] for op, payload in requests if op == 1]
    assert keys == [29, 42, 106, 106, 42, 29]
    assert wl.dec_uint(requests[-1][1])[0] == 0


def test_typing_wraps_capitals_in_shift(driver, compositor):
    driver.type_text("aB")
    requests = sent(compositor, driver, "keyboard", 20)
    keys = [(wl.dec_uint(p, 4)[0], wl.dec_uint(p, 8)[0]) for op, p in requests if op == 1]
    assert keys == [(30, 1), (30, 0), (42, 1), (48, 1), (48, 0), (42, 0)]


def test_a_move_sends_an_absolute_position_in_the_output_extent_then_a_frame(driver, compositor):
    driver.move(400, 300)
    requests = sent(compositor, driver, "pointer", 12)
    ops = [op for op, _ in requests]
    assert ops == [1, 4]
    values = [wl.dec_uint(requests[0][1], 4 * i)[0] for i in range(5)]
    assert values[1:] == [400, 300, 1920, 1080]
    assert driver.position == (400, 300)


def test_clicks_drag_and_scroll_use_the_linux_button_codes(driver, compositor):
    wl.run_command(driver, "click right")
    wl.run_command(driver, "press left")
    wl.run_command(driver, "release left")
    driver.drag(0, 0, 30, 30, steps=3)
    wl.run_command(driver, "scroll 2")
    requests = sent(compositor, driver, "pointer", 30)
    buttons = [(wl.dec_uint(p, 4)[0], wl.dec_uint(p, 8)[0]) for op, p in requests if op == 2]
    assert buttons[:4] == [(0x111, 1), (0x111, 0), (0x110, 1), (0x110, 0)]
    assert buttons[4:] == [(0x110, 1), (0x110, 0)]
    wheel = [p for op, p in requests if op == 3]
    assert wl.dec_uint(wheel[0], 4)[0] == 0
    assert wheel[0][8:12] == wl.enc_fixed(20)


def test_ime_commands_encode_preedit_commit_and_cancel(driver, compositor):
    ime = driver.client.ime_id
    compositor.send(ime, 0)
    compositor.send(ime, 5)
    assert wl.run_command(driver, "ime wait") == "ok active"
    assert wl.run_command(driver, "ime preedit にほん") == "ok"
    assert wl.run_command(driver, "ime commit 日本") == "ok"
    assert wl.run_command(driver, "ime cancel") == "ok"
    assert wl.run_command(driver, "ime nonsense").startswith("error: unknown ime action")
    requests = sent(compositor, driver.client, "ime_id", 0)
    ops = [op for op, _ in requests]
    # preedit: set_preedit, commit; commit: clear, commit_string, commit; cancel: clear, commit
    assert ops == [1, 3, 1, 0, 3, 1, 3]
    text, offset = wl.dec_string(requests[0][1])
    assert text == "にほん"
    assert requests[1][1] == wl.enc_uint(1)
    assert wl.dec_string(requests[3][1])[0] == "日本"


def test_ime_wait_reports_failure_when_the_text_field_never_enables_it(driver, monkeypatch):
    assert driver.ime_wait(timeout=0.1) is False
    monkeypatch.setattr(driver, "ime_wait", lambda timeout=5.0: False)
    assert wl.run_command(driver, "ime wait") == "error: ime never activated"


def test_run_command_covers_every_verb_and_reports_unknown_ones(driver):
    assert wl.run_command(driver, "") == "ok"
    assert wl.run_command(driver, "key a") == "ok"
    assert wl.run_command(driver, "type hi") == "ok"
    assert wl.run_command(driver, "move 3 4") == "ok"
    assert wl.run_command(driver, "sleep 1") == "ok"
    assert wl.run_command(driver, "quit") == "quit"
    assert wl.run_command(driver, "explode") == "error: unknown command 'explode'"
    with pytest.raises(ValueError):
        wl.run_command(driver, "key Hyper+a")
    with pytest.raises(KeyError):
        wl.run_command(driver, "click banana")


def test_serve_writes_one_result_line_per_command_until_quit(driver, tmp_path):
    fifo = tmp_path / "commands"
    os.mkfifo(fifo)
    log = tmp_path / "results.log"

    def feed():
        with open(fifo, "w") as out:
            out.write("move 1 2\nkey Hyper+a\nquit\n")

    threading.Thread(target=feed, daemon=True).start()
    wl.serve(driver, str(fifo), str(log))
    assert log.read_text().splitlines()[0] == "ready"
    lines = log.read_text().splitlines()[1:]
    assert lines[0] == "ok"
    assert lines[1].startswith("error:")
    assert lines[2] == "quit"


def test_connect_reaches_a_listening_socket(socket_dir):
    path = socket_dir / "wayland-test"
    server = listening_socket(path)
    server.listen(1)
    client = wl.Client.connect(str(path))
    conn, _ = server.accept()
    client.send(b"abcd")
    assert conn.recv(4) == b"abcd"
    client.sock.close()
    conn.close()
    server.close()


def test_a_closed_connection_is_reported():
    ours, theirs = socket.socketpair()
    client = wl.Client(ours)
    theirs.close()
    with pytest.raises(SystemExit, match="closed the connection"):
        client.pump(0.05)


def test_compile_keymap_runs_xkbcli_for_the_us_layout(monkeypatch):
    calls = []

    class Result:
        stdout = "xkb_keymap {}"

    def fake_run(argv, **kwargs):
        calls.append((argv, kwargs))
        return Result()

    monkeypatch.setattr(wl.subprocess, "run", fake_run)
    assert wl.compile_keymap() == "xkb_keymap {}"
    assert calls[0][0] == ["xkbcli", "compile-keymap", "--layout", "us"]


def test_main_checks_usage_then_serves_a_private_session(monkeypatch, tmp_path):
    monkeypatch.setattr(wl.sys, "argv", ["wl_input.py"])
    with pytest.raises(SystemExit, match="usage"):
        wl.main()
    served = {}
    monkeypatch.setattr(wl.sys, "argv", ["wl_input.py", "--fifo", "f", "--log", "l"])
    monkeypatch.setattr(wl, "check_private_runtime_dir", lambda env, uid: "/private/wayland-1")
    monkeypatch.setattr(wl.Client, "connect", lambda path: served.setdefault("path", path) and "client")
    monkeypatch.setattr(wl, "compile_keymap", lambda: "keymap")
    monkeypatch.setattr(wl, "Driver", lambda client, keymap: (client, keymap))
    monkeypatch.setattr(wl, "serve", lambda driver, fifo, log: served.update(driver=driver, fifo=fifo, log=log))
    wl.main()
    assert served == {"path": "/private/wayland-1", "driver": ("client", "keymap"), "fifo": "f", "log": "l"}


def test_a_protocol_error_names_the_code_and_message_when_dispatched_directly():
    ours, _ = socket.socketpair()
    client = wl.Client(ours)
    with pytest.raises(SystemExit, match="error 7: boom"):
        client.dispatch(1, 0, wl.enc_uint(5) + wl.enc_uint(7) + wl.enc_string("boom"))


def test_socket_cases_pass_with_a_long_tmpdir(tmp_path, monkeypatch):
    long_tmpdir = tmp_path / ("x" * 110)
    long_tmpdir.mkdir()
    monkeypatch.setenv("TMPDIR", str(long_tmpdir))
    cases = [
        "test_the_guard_returns_the_socket_path_for_a_private_directory",
        "test_the_guard_refuses_a_symlink_to_a_socket_outside_the_runtime_dir",
        "test_connect_reaches_a_listening_socket",
    ]
    subprocess.run(
        [sys.executable, "-m", "pytest", "-q", *(f"{__file__}::{case}" for case in cases)],
        check=True,
    )
