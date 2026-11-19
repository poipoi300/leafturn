#!/usr/bin/env python3
"""Synthetic input for a private headless sway: keys, pointer and an input method.

Headless sway has no input devices, so a window never gets focus or keys.
This driver binds three compositor protocols over the raw Wayland wire format
(no client library is installed here):

* ``zwp_virtual_keyboard_v1``    keys and modifiers
* ``zwlr_virtual_pointer_v1``    pointer motion, buttons, wheel
* ``zwp_input_method_v2``        a fake IME that sends preedit and commit

It refuses to run unless ``XDG_RUNTIME_DIR`` is a private directory it owns
that is not the user's real runtime directory, so it cannot reach a live
session by mistake.

Commands are read one per line from a FIFO; each produces one result line in
the log file (``ok`` or ``error: ...``)::

    key Ctrl+Shift+Right      press and release a chord
    type hello                type ASCII text
    move 400 300              absolute pointer position in pixels
    click [left|right|middle]
    press left | release left
    drag 100 100 900 500      press, move in steps, release
    scroll 1                  wheel steps (positive is down)
    ime preedit にほん        set the preedit string
    ime commit 日本           commit text and clear the preedit
    ime cancel                clear the preedit without committing
    ime wait                  block until a text field enables the IME
    sleep 300                 milliseconds
    quit
"""

from __future__ import annotations

import os
import select
import socket
import stat
import struct
import subprocess
import sys
import time
from dataclasses import dataclass, field

# --- Wire format -----------------------------------------------------------

DISPLAY_ID = 1


def pad4(length: int) -> int:
    return (length + 3) & ~3


def enc_uint(value: int) -> bytes:
    return struct.pack("<I", value)


def enc_int(value: int) -> bytes:
    return struct.pack("<i", value)


def enc_fixed(value: float) -> bytes:
    return struct.pack("<i", round(value * 256))


def enc_string(text: str) -> bytes:
    data = text.encode() + b"\0"
    return struct.pack("<I", len(data)) + data + b"\0" * (pad4(len(data)) - len(data))


def encode_message(object_id: int, opcode: int, payload: bytes = b"") -> bytes:
    """A Wayland message: object id, then size and opcode, then the arguments."""
    assert len(payload) % 4 == 0, "arguments must be 4-byte aligned"
    return struct.pack("<IHH", object_id, opcode, 8 + len(payload)) + payload


def decode_messages(buffer: bytes) -> tuple[list[tuple[int, int, bytes]], bytes]:
    """Split a byte stream into (object, opcode, payload) and the unparsed rest."""
    messages = []
    offset = 0
    while len(buffer) - offset >= 8:
        object_id, opcode, size = struct.unpack_from("<IHH", buffer, offset)
        if size < 8 or len(buffer) - offset < size:
            break
        messages.append((object_id, opcode, buffer[offset + 8 : offset + size]))
        offset += size
    return messages, buffer[offset:]


def dec_uint(payload: bytes, offset: int = 0) -> tuple[int, int]:
    return struct.unpack_from("<I", payload, offset)[0], offset + 4


def dec_string(payload: bytes, offset: int = 0) -> tuple[str, int]:
    length, offset = dec_uint(payload, offset)
    text = payload[offset : offset + max(length - 1, 0)].decode()
    return text, offset + pad4(length)


# --- Keys ------------------------------------------------------------------

# Linux evdev key codes for a US layout.
_ROWS = {
    "1234567890": 2,
    "qwertyuiop": 16,
    "asdfghjkl": 30,
    "zxcvbnm": 44,
}
KEYCODES: dict[str, int] = {
    char: base + index for row, base in _ROWS.items() for index, char in enumerate(row)
}
KEYCODES.update(
    {
        "escape": 1, "minus": 12, "equal": 13, "backspace": 14, "tab": 15,
        "enter": 28, "space": 57, "f1": 59, "f2": 60, "f3": 61, "f4": 62,
        "f5": 63, "f6": 64, "f7": 65, "f8": 66, "f9": 67, "f10": 68,
        "home": 102, "up": 103, "pageup": 104, "left": 105, "right": 106,
        "end": 107, "down": 108, "pagedown": 109, "insert": 110, "delete": 111,
        "comma": 51, "period": 52, "slash": 53,
    }
)
MODIFIER_KEYS = {"shift": 42, "ctrl": 29, "alt": 56, "meta": 125}
MODIFIER_MASKS = {"shift": 1, "ctrl": 4, "alt": 8, "meta": 64}
BUTTONS = {"left": 0x110, "right": 0x111, "middle": 0x112}
SHIFTED = {"!": "1", "@": "2", "#": "3", "$": "4", "%": "5", "^": "6", "&": "7", "*": "8"}


def parse_chord(text: str) -> tuple[list[str], str]:
    """Modifiers (lower case) and the key name of ``Ctrl+Shift+Right``."""
    parts = [part.strip().lower() for part in text.split("+")]
    key = parts[-1]
    modifiers = parts[:-1]
    unknown = [m for m in modifiers if m not in MODIFIER_KEYS]
    if unknown or key not in KEYCODES:
        raise ValueError(f"cannot press {text!r}")
    return modifiers, key


def type_plan(text: str) -> list[tuple[bool, str]]:
    """(needs_shift, key name) for each character of ASCII text."""
    plan = []
    for char in text:
        if char == " ":
            plan.append((False, "space"))
        elif char in SHIFTED:
            plan.append((True, SHIFTED[char]))
        elif char.isascii() and char.isalpha():
            plan.append((char.isupper(), char.lower()))
        elif char in KEYCODES:
            plan.append((False, char))
        else:
            raise ValueError(f"cannot type {char!r}; use ime commit for non-ASCII text")
    return plan


# --- Isolation guard ---------------------------------------------------------


def check_private_runtime_dir(environ: dict[str, str], uid: int) -> str:
    """The socket path, after proving the session is private to this run."""
    runtime = environ.get("XDG_RUNTIME_DIR")
    display = environ.get("WAYLAND_DISPLAY")
    if not runtime or not display:
        raise SystemExit("XDG_RUNTIME_DIR and WAYLAND_DISPLAY must both be set")
    if os.path.realpath(runtime) == os.path.realpath(f"/run/user/{uid}"):
        raise SystemExit("refusing to drive the user's own runtime dir")
    if os.stat(runtime).st_uid != uid or os.stat(runtime).st_mode & 0o077:
        raise SystemExit(f"{runtime} must be private to this user (mode 700)")
    if "/" in display or display in (".", ".."):
        raise SystemExit(f"WAYLAND_DISPLAY {display!r} must be a socket name inside the runtime dir")
    path = os.path.join(runtime, display)
    if not os.path.exists(path):
        raise SystemExit(f"no Wayland socket at {path}")
    resolved = os.path.realpath(path)
    if os.path.dirname(resolved) != os.path.realpath(runtime):
        raise SystemExit(f"{path} resolves outside the private runtime dir")
    if not stat.S_ISSOCK(os.stat(resolved).st_mode):
        raise SystemExit(f"{path} is not a socket")
    return path


# --- Client ----------------------------------------------------------------


@dataclass
class Client:
    sock: socket.socket
    next_id: int = 2
    pending: bytes = b""
    globals: dict[str, tuple[int, int]] = field(default_factory=dict)
    ime_active: bool = False
    ime_pending_active: bool = False
    ime_serial: int = 0
    ime_events: list[str] = field(default_factory=list)
    ime_id: int = 0

    @classmethod
    def connect(cls, path: str) -> Client:
        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        sock.connect(path)
        return cls(sock)

    def new_id(self) -> int:
        self.next_id += 1
        return self.next_id - 1

    def send(self, data: bytes, fds: list[int] | None = None) -> None:
        if fds:
            socket.send_fds(self.sock, [data], fds)
        else:
            self.sock.sendall(data)

    def pump(self, timeout: float = 0.0) -> None:
        """Read and dispatch whatever the compositor has sent."""
        while select.select([self.sock], [], [], timeout)[0]:
            chunk = self.sock.recv(65536)
            if not chunk:
                raise SystemExit("the compositor closed the connection")
            messages, self.pending = decode_messages(self.pending + chunk)
            for object_id, opcode, payload in messages:
                self.dispatch(object_id, opcode, payload)
            timeout = 0.0

    def dispatch(self, object_id: int, opcode: int, payload: bytes) -> None:
        if object_id == DISPLAY_ID and opcode == 0:
            _, offset = dec_uint(payload)
            code, offset = dec_uint(payload, offset)
            message, _ = dec_string(payload, offset)
            raise SystemExit(f"wayland protocol error {code}: {message}")
        if object_id == self.ime_id and self.ime_id:
            names = {0: "activate", 1: "deactivate", 4: "content_type", 5: "done", 6: "unavailable"}
            name = names.get(opcode)
            if name:
                self.ime_events.append(name)
            # The protocol applies activate and deactivate only at `done`.
            if name == "activate":
                self.ime_pending_active = True
            elif name == "deactivate":
                self.ime_pending_active = False
            elif name == "done":
                self.ime_active = self.ime_pending_active
                self.ime_serial += 1
            elif name == "unavailable":
                raise SystemExit("another input method already owns this seat")

    def list_globals(self) -> None:
        registry = self.new_id()
        self.send(encode_message(DISPLAY_ID, 1, enc_uint(registry)))
        deadline = time.monotonic() + 5
        seen_sync = False
        callback = self.new_id()
        self.send(encode_message(DISPLAY_ID, 0, enc_uint(callback)))
        while time.monotonic() < deadline and not seen_sync:
            if not select.select([self.sock], [], [], 0.1)[0]:
                continue
            chunk = self.sock.recv(65536)
            messages, self.pending = decode_messages(self.pending + chunk)
            for object_id, opcode, payload in messages:
                if object_id == registry and opcode == 0:
                    name, offset = dec_uint(payload)
                    interface, offset = dec_string(payload, offset)
                    version, _ = dec_uint(payload, offset)
                    self.globals[interface] = (name, version)
                elif object_id == callback:
                    seen_sync = True
                else:
                    self.dispatch(object_id, opcode, payload)
        self.registry = registry

    def bind(self, interface: str, version: int) -> int:
        if interface not in self.globals:
            raise SystemExit(f"the compositor does not offer {interface}")
        name, offered = self.globals[interface]
        object_id = self.new_id()
        payload = enc_uint(name) + enc_string(interface) + enc_uint(min(version, offered)) + enc_uint(object_id)
        self.send(encode_message(self.registry, 0, payload))
        return object_id


class Driver:
    def __init__(self, client: Client, keymap_text: str):
        self.client = client
        c = client
        c.list_globals()
        self.seat = c.bind("wl_seat", 1)
        keyboards = c.bind("zwp_virtual_keyboard_manager_v1", 1)
        self.keyboard = c.new_id()
        c.send(encode_message(keyboards, 0, enc_uint(self.seat) + enc_uint(self.keyboard)))
        self._send_keymap(keymap_text)
        pointers = c.bind("zwlr_virtual_pointer_manager_v1", 1)
        self.pointer = c.new_id()
        c.send(encode_message(pointers, 0, enc_uint(self.seat) + enc_uint(self.pointer)))
        self.ime_available = "zwp_input_method_manager_v2" in c.globals
        if self.ime_available:
            managers = c.bind("zwp_input_method_manager_v2", 1)
            c.ime_id = c.new_id()
            c.send(encode_message(managers, 0, enc_uint(self.seat) + enc_uint(c.ime_id)))
        self.size = (1920, 1080)
        self.position = (0, 0)
        c.pump(0.2)

    def now(self) -> int:
        return int(time.monotonic() * 1000) & 0xFFFFFFFF

    def _send_keymap(self, text: str) -> None:
        data = text.encode() + b"\0"
        fd = os.memfd_create("keymap")
        os.write(fd, data)
        payload = enc_uint(1) + enc_uint(len(data))  # xkb_v1, size (fd travels out of band)
        self.client.send(encode_message(self.keyboard, 0, payload), [fd])
        os.close(fd)

    def key_event(self, keycode: int, down: bool) -> None:
        payload = enc_uint(self.now()) + enc_uint(keycode) + enc_uint(1 if down else 0)
        self.client.send(encode_message(self.keyboard, 1, payload))

    def modifiers(self, held: list[str]) -> None:
        mask = sum(MODIFIER_MASKS[name] for name in held)
        payload = enc_uint(mask) + enc_uint(0) + enc_uint(0) + enc_uint(0)
        self.client.send(encode_message(self.keyboard, 2, payload))

    def press_chord(self, text: str) -> None:
        held, key = parse_chord(text)
        self.modifiers(held)
        for name in held:
            self.key_event(MODIFIER_KEYS[name], True)
        self.key_event(KEYCODES[key], True)
        self.key_event(KEYCODES[key], False)
        for name in reversed(held):
            self.key_event(MODIFIER_KEYS[name], False)
        self.modifiers([])
        self.settle()

    def type_text(self, text: str) -> None:
        for shifted, key in type_plan(text):
            if shifted:
                self.modifiers(["shift"])
                self.key_event(MODIFIER_KEYS["shift"], True)
            self.key_event(KEYCODES[key], True)
            self.key_event(KEYCODES[key], False)
            if shifted:
                self.key_event(MODIFIER_KEYS["shift"], False)
                self.modifiers([])
            self.settle(0.02)

    def move(self, x: int, y: int) -> None:
        width, height = self.size
        payload = b"".join(enc_uint(v) for v in (self.now(), x, y, width, height))
        self.client.send(encode_message(self.pointer, 1, payload))
        self.client.send(encode_message(self.pointer, 4))  # frame
        self.position = (x, y)
        self.settle(0.02)

    def button(self, name: str, down: bool) -> None:
        payload = enc_uint(self.now()) + enc_uint(BUTTONS[name]) + enc_uint(1 if down else 0)
        self.client.send(encode_message(self.pointer, 2, payload))
        self.client.send(encode_message(self.pointer, 4))
        self.settle(0.05)

    def drag(self, x1: int, y1: int, x2: int, y2: int, steps: int = 30) -> None:
        self.move(x1, y1)
        self.button("left", True)
        for step in range(1, steps + 1):
            self.move(x1 + (x2 - x1) * step // steps, y1 + (y2 - y1) * step // steps)
            time.sleep(0.01)
        self.button("left", False)

    def scroll(self, steps: float) -> None:
        payload = enc_uint(self.now()) + enc_uint(0) + enc_fixed(steps * 10)
        self.client.send(encode_message(self.pointer, 3, payload))
        self.client.send(encode_message(self.pointer, 4))
        self.settle(0.05)

    # --- input method ---

    def ime_wait(self, timeout: float = 5.0) -> bool:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline and not self.client.ime_active:
            self.client.pump(0.05)
        return self.client.ime_active

    def ime_preedit(self, text: str) -> None:
        end = len(text.encode())
        self.client.send(encode_message(self.client.ime_id, 1, enc_string(text) + enc_int(end) + enc_int(end)))
        self.client.send(encode_message(self.client.ime_id, 3, enc_uint(self.client.ime_serial)))
        self.settle(0.1)

    def ime_commit(self, text: str) -> None:
        self.client.send(encode_message(self.client.ime_id, 1, enc_string("") + enc_int(0) + enc_int(0)))
        self.client.send(encode_message(self.client.ime_id, 0, enc_string(text)))
        self.client.send(encode_message(self.client.ime_id, 3, enc_uint(self.client.ime_serial)))
        self.settle(0.1)

    def ime_cancel(self) -> None:
        self.client.send(encode_message(self.client.ime_id, 1, enc_string("") + enc_int(0) + enc_int(0)))
        self.client.send(encode_message(self.client.ime_id, 3, enc_uint(self.client.ime_serial)))
        self.settle(0.1)

    def settle(self, seconds: float = 0.05) -> None:
        self.client.pump(seconds)


def run_command(driver: Driver, line: str) -> str:
    words = line.split(maxsplit=1)
    if not words:
        return "ok"
    verb, rest = words[0], (words[1] if len(words) > 1 else "")
    if verb == "key":
        driver.press_chord(rest)
    elif verb == "type":
        driver.type_text(rest)
    elif verb == "move":
        x, y = (int(v) for v in rest.split())
        driver.move(x, y)
    elif verb == "click":
        name = rest or "left"
        driver.button(name, True)
        driver.button(name, False)
    elif verb in ("press", "release"):
        driver.button(rest or "left", verb == "press")
    elif verb == "drag":
        driver.drag(*(int(v) for v in rest.split()))
    elif verb == "scroll":
        driver.scroll(float(rest))
    elif verb == "ime":
        action, _, argument = rest.partition(" ")
        if not driver.ime_available:
            return "error: no input-method protocol"
        if action == "wait":
            return "ok active" if driver.ime_wait() else "error: ime never activated"
        if action == "preedit":
            driver.ime_preedit(argument)
        elif action == "commit":
            driver.ime_commit(argument)
        elif action == "cancel":
            driver.ime_cancel()
        else:
            return f"error: unknown ime action {action!r}"
    elif verb == "sleep":
        time.sleep(int(rest) / 1000)
        driver.settle(0)
    elif verb == "quit":
        return "quit"
    else:
        return f"error: unknown command {verb!r}"
    return "ok"


def compile_keymap() -> str:
    return subprocess.run(
        ["xkbcli", "compile-keymap", "--layout", "us"], check=True, capture_output=True, text=True
    ).stdout


def serve(driver: Driver, fifo: str, log: str) -> None:
    """Run commands from a FIFO, one result line per command into ``log``."""
    with open(log, "a", buffering=1) as out:
        print("ready", file=out, flush=True)
        while True:
            with open(fifo) as lines:
                for line in lines:
                    try:
                        result = run_command(driver, line.strip())
                    except (ValueError, KeyError) as error:
                        result = f"error: {error}"
                    print(result, file=out, flush=True)
                    if result == "quit":
                        return


def main() -> None:
    args = sys.argv[1:]
    if len(args) != 4 or args[0] != "--fifo" or args[2] != "--log":
        raise SystemExit("usage: wl_input.py --fifo PATH --log PATH")
    path = check_private_runtime_dir(dict(os.environ), os.getuid())
    serve(Driver(Client.connect(path), compile_keymap()), args[1], args[3])


if __name__ == "__main__":
    main()
