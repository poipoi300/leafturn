"""Pure helpers of the spike A input driver: wire encoding, chords, isolation guard."""

import importlib.util
import os
import socket
import sys
from pathlib import Path

import pytest

SCRIPT = Path(__file__).resolve().parents[1] / "spikes/a-windows-input/scripts/wl_input.py"
spec = importlib.util.spec_from_file_location("wl_input", SCRIPT)
wl = importlib.util.module_from_spec(spec)
# dataclasses resolve annotations through sys.modules, so register before executing.
sys.modules["wl_input"] = wl
spec.loader.exec_module(wl)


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


def listening_socket(path):
    server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    server.bind(str(path))
    return server


def test_the_guard_returns_the_socket_path_for_a_private_directory(tmp_path):
    tmp_path.chmod(0o700)
    server = listening_socket(tmp_path / "wayland-9")
    path = wl.check_private_runtime_dir(
        {"XDG_RUNTIME_DIR": str(tmp_path), "WAYLAND_DISPLAY": "wayland-9"}, os.getuid()
    )
    server.close()
    assert path == str(tmp_path / "wayland-9")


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


def test_the_guard_refuses_a_symlink_to_a_socket_outside_the_runtime_dir(tmp_path):
    outside = tmp_path / "outside"
    outside.mkdir()
    server = listening_socket(outside / "real")
    runtime = tmp_path / "runtime"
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
