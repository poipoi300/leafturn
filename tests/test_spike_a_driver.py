"""Pure helpers of the spike A input driver: wire encoding, chords, isolation guard."""

import importlib.util
import os
from pathlib import Path

import pytest

SCRIPT = Path(__file__).resolve().parents[1] / "spikes/a-windows-input/scripts/wl_input.py"
spec = importlib.util.spec_from_file_location("wl_input", SCRIPT)
wl = importlib.util.module_from_spec(spec)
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


def test_the_guard_returns_the_socket_path_for_a_private_directory(tmp_path):
    tmp_path.chmod(0o700)
    (tmp_path / "wayland-9").touch()
    path = wl.check_private_runtime_dir(
        {"XDG_RUNTIME_DIR": str(tmp_path), "WAYLAND_DISPLAY": "wayland-9"}, os.getuid()
    )
    assert path == str(tmp_path / "wayland-9")


def test_the_guard_reports_a_missing_socket(tmp_path):
    tmp_path.chmod(0o700)
    with pytest.raises(SystemExit, match="no Wayland socket"):
        wl.check_private_runtime_dir(
            {"XDG_RUNTIME_DIR": str(tmp_path), "WAYLAND_DISPLAY": "wayland-9"}, os.getuid()
        )
