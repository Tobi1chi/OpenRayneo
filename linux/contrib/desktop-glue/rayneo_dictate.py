#!/usr/bin/env python3
r"""Push-to-talk and Smart Crown dictation from RayNeo iO glasses into Wayland.

Pipeline: trigger -> OpenRayneo bridge mic session -> PipeWire
``openrayneo.channel1`` (bone conduction) PCM -> persistent CUDA
``faster-whisper`` (``large-v3-turbo``) -> ``wl-copy`` + ``ydotool`` paste into
the focused GNOME/Wayland window.

Triggers:

- Hotkey push-to-talk toggle: bind a GNOME custom shortcut (Settings ->
  Keyboard -> Custom Shortcuts) to
  ``uv run --no-project python /path/to/rayneo_dictate.py --toggle-ptt``.
  First press calls ``POST /v1/virtual-mic/start``; the second press (or
  silence after speech) stops, transcribes and pastes.
- Smart Crown: ``--daemon`` polls ``GET /v1/assistant/native`` every 250 ms,
  tracks ``sequence``, and on a new ``wake`` or ``next_round`` event (``rc``
  1..6) calls ``POST /v1/assistant/native/start``; the glasses ``exit`` event
  or silence stops the capture. A round that arrives while the previous one is
  still transcribing is retried on the next tick instead of being dropped.

Run the daemon (preloads the Whisper model once and keeps it on the GPU)::

    uv run --no-project --with faster-whisper --with numpy \
        --with nvidia-cublas-cu12 --with nvidia-cudnn-cu12 \
        python rayneo_dictate.py --daemon

``--toggle-ptt`` talks to the daemon over ``$XDG_RUNTIME_DIR/openrayneo-dictate.sock``;
without a daemon it runs one capture in-process, stopping on silence.

One-time GNOME/Wayland ``/dev/uinput`` setup for ``ydotool``::

    sudo apt install wl-clipboard ydotool
    echo 'KERNEL=="uinput", GROUP="input", MODE="0660", OPTIONS+="static_node=uinput"' \
        | sudo tee /etc/udev/rules.d/80-uinput.rules
    sudo udevadm control --reload-rules && sudo udevadm trigger
    sudo usermod -aG input "$USER"        # log out and back in once
    systemctl --user enable --now ydotool

Environment: ``OPENRAYNEO_TOKEN`` (else ``$XDG_CONFIG_HOME/openrayneo/token``,
defaulting to ``~/.config/openrayneo/token``),
``RAYNEO_PASTE_MODE=terminal|standard`` (override focused-window detection),
``YDOTOOL_SOCKET`` (when the ydotool user service uses a non-default socket).

Terminal-aware paste: terminals get ``Ctrl+Shift+V``, other windows ``Ctrl+V``;
the focused window class comes from the GNOME Shell "Window Calls" extension.
"""

from __future__ import annotations

import argparse
import http.client
import json
import os
import socket
import sys
import threading
import urllib.error
import urllib.parse
import urllib.request
import uuid
from pathlib import Path
from typing import Callable

_GLUE_DIR = os.path.dirname(os.path.abspath(__file__))
if _GLUE_DIR not in sys.path:  # also importable when loaded by file path
    sys.path.insert(0, _GLUE_DIR)
from dictate_backends import (  # noqa: E402,F401  (re-exported public API)
    CHANNEL1_NODE, KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_V, PIPE_POLL_S, SAMPLE_RATE,
    TERMINAL_WM_CLASSES, PipeWireRecorder, WhisperTranscriber, _default_runner,
    focused_window_is_terminal, is_terminal_wm_class, parse_window_calls_output,
    paste_keystroke, paste_text, pcm_rms, pipe_reader, stop_process,
)

DEFAULT_BASE_URL = "http://127.0.0.1:8765"
ALLOWED_LOOPBACK_HOSTS = frozenset({"127.0.0.1", "localhost", "::1"})
DEFAULT_TIMEOUT_S = 8.0  # > bridge 5 s glasses accept window + decoder setup/BLE write
POLL_INTERVAL_S = 0.25
CONTROL_CLIENT_TIMEOUT_S = 1.0
CROWN_ROUND_KINDS = ("wake", "next_round")

HELP_EPILOG = "Triggers:" + __doc__.split("\nTriggers:", 1)[1]


# --- Bridge HTTP client ---


class BridgeHTTPError(RuntimeError):
    def __init__(self, status: int, payload: dict):
        super().__init__(f"HTTP {status}: {payload.get('error', payload)}")
        self.status = status
        self.payload = payload


# Everything a bridge call can raise when the bridge is down, slow, or cut off
# mid-response (``http.client.IncompleteRead``); callers fail open on these.
BRIDGE_ERRORS = (OSError, BridgeHTTPError, ValueError, http.client.HTTPException)


class _NoRedirectHandler(urllib.request.HTTPRedirectHandler):
    """Refuse 3xx so the bearer token never follows a redirect off loopback."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None  # urllib then raises HTTPError(code)


def build_loopback_opener() -> urllib.request.OpenerDirector:
    """Opener that ignores ``*_proxy`` environment variables and refuses redirects."""
    return urllib.request.build_opener(urllib.request.ProxyHandler({}), _NoRedirectHandler())


_OPENER = build_loopback_opener()


def config_dir(env: dict | None = None) -> Path:
    """``$XDG_CONFIG_HOME/openrayneo``, else ``~/.config/openrayneo`` (as the daemon)."""
    env = os.environ if env is None else env
    xdg = env.get("XDG_CONFIG_HOME")
    if xdg:
        return Path(xdg) / "openrayneo"
    home = env.get("HOME")
    return (Path(home) if home else Path.home()) / ".config" / "openrayneo"


def is_timeout(error: BaseException) -> bool:
    if isinstance(error, urllib.error.URLError) and isinstance(error.reason, BaseException):
        return is_timeout(error.reason)
    return isinstance(error, (TimeoutError, socket.timeout))


def validate_loopback_base_url(base_url: str) -> str:
    """Validate and normalize an ``http://`` loopback bridge base URL (127.0.0.1/localhost/[::1])."""
    if (not isinstance(base_url, str) or not base_url
            or any(c.isspace() or ord(c) < 0x20 or ord(c) == 0x7F for c in base_url)):
        raise ValueError("bridge URL must be a non-empty http loopback URL without whitespace")
    parts = urllib.parse.urlsplit(base_url)
    try:
        port = parts.port
    except ValueError as err:
        raise ValueError(f"invalid bridge URL port: {err}") from None
    if (parts.scheme != "http" or parts.hostname not in ALLOWED_LOOPBACK_HOSTS
            or port is None or not (1 <= port <= 65535)
            or parts.username is not None or parts.password is not None
            or parts.path not in ("", "/") or parts.query or parts.fragment):
        raise ValueError(
            "bridge URL must be http://127.0.0.1:PORT, http://localhost:PORT, or http://[::1]:PORT"
        )
    host = f"[{parts.hostname}]" if ":" in parts.hostname else parts.hostname
    return f"http://{host}:{port}"


class BridgeClient:
    """Minimal stdlib client for the frozen OpenRayneo localhost HTTP API."""

    def __init__(self, base_url: str = DEFAULT_BASE_URL, token: str = "",
                 timeout_s: float = DEFAULT_TIMEOUT_S):
        self.base_url = validate_loopback_base_url(base_url)
        self.token = token
        self.timeout_s = timeout_s

    def _request(self, method: str, path: str, payload: dict | None = None) -> dict:
        base_url = validate_loopback_base_url(self.base_url)
        headers = {"Accept": "application/json"}
        data = None
        if payload is not None:
            data = json.dumps(payload).encode("utf-8")
            headers["Content-Type"] = "application/json"
        if self.token:
            headers["Authorization"] = f"Bearer {self.token}"
        request = urllib.request.Request(base_url + path, data=data, method=method,
                                         headers=headers)
        try:
            with _OPENER.open(request, timeout=self.timeout_s) as response:
                raw = response.read()
        except urllib.error.HTTPError as error:
            with error:
                raw = error.read()
            try:
                body = json.loads(raw) if raw else {}
            except ValueError:
                body = {"error": raw.decode("utf-8", "replace")}
            raise BridgeHTTPError(error.code, body if isinstance(body, dict) else {}) from None
        parsed = json.loads(raw) if raw else {}
        return parsed if isinstance(parsed, dict) else {}

    def health(self) -> dict:
        return self._request("GET", "/health")

    def _start_or_release(self, path: str, payload: dict, release: Callable[[], object]) -> dict:
        # A timed-out start may still be accepted by the glasses just after we
        # gave up; release ONLY our own scoped session ID so another client's
        # session is never stopped.
        try:
            return self._request("POST", path, payload)
        except BRIDGE_ERRORS as error:
            if is_timeout(error):
                try:
                    release()
                except BRIDGE_ERRORS:
                    pass
            raise

    def start_virtual_mic(self, duration: int = 3600, language: str = "en-US",
                          sid: str | None = None) -> dict:
        session_sid = str(uuid.uuid4()) if sid is None else sid
        if not isinstance(session_sid, str) or not session_sid.strip():
            raise ValueError("sid must be a non-empty string")
        return self._start_or_release(
            "/v1/virtual-mic/start",
            {"duration": int(duration), "language": language, "sid": session_sid},
            lambda: self.stop_virtual_mic(session_sid),
        )

    def stop_virtual_mic(self, sid: str | None = None) -> dict:
        return self._request("POST", "/v1/virtual-mic/stop",
                             {} if sid is None else {"sid": sid})

    def get_native_assistant(self) -> dict:
        return self._request("GET", "/v1/assistant/native")

    def start_native_assistant(self, wake_id: str, duration: int = 60) -> dict:
        return self._start_or_release("/v1/assistant/native/start",
                                      {"wakeID": wake_id, "duration": int(duration)},
                                      lambda: self.stop_native_assistant(wake_id))

    def stop_native_assistant(self, wake_id: str | None = None) -> dict:
        return self._request("POST", "/v1/assistant/native/stop",
                             {} if wake_id is None else {"wakeID": wake_id})


# --- Smart Crown poller ---


def _wake_rc(event: dict, snapshot: dict) -> int | None:
    for source in (event.get("body"), snapshot.get("wake")):
        if isinstance(source, dict):
            rc = source.get("rc")
            if isinstance(rc, int) and not isinstance(rc, bool):
                return rc
    return None


class CrownPoller:
    """Track ``GET /v1/assistant/native`` ``sequence`` and dispatch Crown events.

    The first poll records a baseline and fires nothing, so stale history is
    never replayed when the daemon starts. Afterwards each new ``wake`` or
    ``next_round`` event (``0x0d type=11`` issues a fresh ``wakeID``) fires
    ``on_wake(event)`` when the bridge reports an active, not-yet-capturing
    round with ``rc`` in 1..6 for that ``wakeID``; each new ``exit`` event fires
    ``on_exit(event)``.

    ``on_wake`` returning ``False`` means "busy, not taken": ``last_sequence``
    stays just before that event so the next poll retries it (``None`` or any
    truthy value counts as handled). Once the bridge moves on (another round,
    capture started, exit) the retried event no longer qualifies and is skipped.
    """

    def __init__(self, client: BridgeClient, on_wake: Callable[[dict], bool | None],
                 on_exit: Callable[[dict], None] | None = None):
        self.client = client
        self.on_wake = on_wake
        self.on_exit = on_exit
        self.last_sequence: int | None = None

    def _startable(self, event: dict, snapshot: dict) -> bool:
        rc = _wake_rc(event, snapshot)
        return bool(snapshot.get("active") and not snapshot.get("capturing")
                    and event.get("wakeID") == snapshot.get("wakeID")
                    and rc is not None and 1 <= rc <= 6)

    def poll_once(self) -> dict:
        snapshot = self.client.get_native_assistant()
        sequence = int(snapshot.get("sequence") or 0)
        previous = self.last_sequence
        if previous is None:
            self.last_sequence = sequence
            return snapshot
        if sequence == previous:
            return snapshot
        if sequence < previous:  # bridge restarted; treat the whole log as new
            previous = -1
            self.last_sequence = -1
        events = sorted(
            (e for e in snapshot.get("events") or [] if isinstance(e, dict)
             and int(e.get("sequence") or 0) > previous),
            key=lambda e: int(e.get("sequence") or 0),
        )
        for event in events:
            event_seq = int(event.get("sequence") or 0)
            kind = event.get("kind")
            if kind in CROWN_ROUND_KINDS and self._startable(event, snapshot):
                handled = self.on_wake(event)
                if handled is not None and not handled:  # busy: retry this round next tick
                    self.last_sequence = event_seq - 1
                    return snapshot
            elif kind == "exit" and self.on_exit is not None:
                self.on_exit(event)
            self.last_sequence = event_seq
        self.last_sequence = sequence
        return snapshot


# --- Dictation controller ---


def _log(message: str):
    print(f"[rayneo_dictate] {message}", file=sys.stderr, flush=True)


class Dictator:
    """One capture at a time: bridge session -> record -> stop -> STT -> paste."""

    def __init__(self, client: BridgeClient, recorder, transcriber,
                 paster: Callable[[str, bool], object] | None = None,
                 terminal_detector: Callable[[], bool] = focused_window_is_terminal,
                 language: str = "en-US", native_duration: int = 60):
        self.client, self.recorder, self.transcriber = client, recorder, transcriber
        self.paster = paster or (lambda text, terminal: paste_text(text, terminal))
        self.terminal_detector = terminal_detector
        self.language, self.native_duration = language, native_duration
        self._lock = threading.Lock()
        self._stop_event: threading.Event | None = None
        self._thread: threading.Thread | None = None
        self.mode: str | None = None  # "ptt" | "crown"
        self.wake_id: str | None = None
        self.session_sid: str | None = None
        self.last_text = ""

    @property
    def busy(self) -> bool:
        return self._thread is not None and self._thread.is_alive()

    def toggle_ptt(self) -> str:
        if self.busy:
            self.stop(wait=False)
            return "stopping"
        return "started" if self.start_ptt() else "busy"

    def start_ptt(self) -> bool:
        with self._lock:
            if self.busy:
                return False
            client_sid = str(uuid.uuid4())
            try:
                status = self.client.start_virtual_mic(language=self.language, sid=client_sid)
            except BRIDGE_ERRORS as error:
                # Only release our own client_sid for custom non-BridgeClient doubles
                # (BridgeClient._start_or_release already sends the sid-scoped stop).
                if is_timeout(error) and not isinstance(self.client, BridgeClient):
                    self._end_session("ptt", client_sid)
                raise
            active_sid = (
                status.get("sid")
                if isinstance(status, dict) and isinstance(status.get("sid"), str) and status.get("sid")
                else client_sid
            )
            self._begin("ptt", active_sid)
            return True

    def start_crown(self, event: dict) -> bool:
        wake_id = event.get("wakeID")
        with self._lock:
            if self.busy or not wake_id:
                return False
            try:
                self.client.start_native_assistant(wake_id, duration=self.native_duration)
            except BRIDGE_ERRORS as error:
                if is_timeout(error) and not isinstance(self.client, BridgeClient):
                    self._end_session("crown", wake_id)
                raise
            self._begin("crown", wake_id)
            return True

    def on_crown_exit(self, event: dict):
        if self.mode == "crown" and event.get("wakeID") in (None, self.wake_id):
            self.stop(wait=False)

    def stop(self, wait: bool = True):
        thread, stop_event = self._thread, self._stop_event
        if stop_event is not None:
            stop_event.set()
        if wait and thread is not None and thread is not threading.current_thread():
            thread.join()

    def wait(self, timeout: float | None = None):
        if self._thread is not None:
            self._thread.join(timeout)

    def _begin(self, mode: str, session_id: str | None):
        self.mode = mode
        self.wake_id = session_id if mode == "crown" else None
        self.session_sid = session_id if mode == "ptt" else None
        self._stop_event = threading.Event()
        self._thread = threading.Thread(target=self._capture, args=(mode, session_id, self._stop_event),
                                        name=f"rayneo-{mode}", daemon=True)
        self._thread.start()

    def _end_session(self, mode: str, session_id: str | None):
        if not session_id:
            return
        try:
            if mode == "ptt":
                self.client.stop_virtual_mic(session_id)
            else:
                self.client.stop_native_assistant(session_id)
        except BRIDGE_ERRORS as error:
            _log(f"stop {mode} failed: {error}")

    def _capture(self, mode: str, session_id: str | None, stop_event: threading.Event):
        try:
            try:
                pcm = self.recorder.record(stop_event)
            finally:
                self._end_session(mode, session_id)
            text = self.transcriber.transcribe(pcm)
            self.last_text = text
            if text:
                self.paster(text, bool(self.terminal_detector()))
        except Exception as error:  # surface in the daemon log, keep the daemon alive
            _log(f"{mode} capture failed: {error!r}")
        finally:
            self.mode, self.wake_id, self.session_sid = None, None, None


# --- Daemon control socket + CLI ---


def default_socket_path() -> str:
    runtime = os.environ.get("XDG_RUNTIME_DIR") or os.environ.get("TMPDIR") or "/tmp"
    return os.path.join(runtime, "openrayneo-dictate.sock")


def _handle_control_command(dictator: Dictator, command: str) -> str:
    try:
        if command == "toggle":
            return dictator.toggle_ptt()
        if command == "start":
            return "started" if dictator.start_ptt() else "busy"
        if command == "stop":
            dictator.stop(wait=False)
            return "stopping"
        return "busy" if dictator.busy else "idle"
    except BRIDGE_ERRORS as error:
        return f"error: {error}"


def serve_control(dictator: Dictator, path: str, ready: threading.Event | None = None,
                  stop: threading.Event | None = None):
    """Accept one-line commands (``toggle``/``start``/``stop``/``status``) on a Unix socket.

    Each client gets ``CONTROL_CLIENT_TIMEOUT_S`` per socket operation; a stalled
    or vanished client is dropped without stalling or ending the control loop.
    """
    if os.path.exists(path):
        os.unlink(path)  # stale socket from a previous daemon
    server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    server.bind(path)
    os.chmod(path, 0o600)
    server.listen(4)
    server.settimeout(0.2)
    if ready is not None:
        ready.set()
    try:
        while stop is None or not stop.is_set():
            try:
                conn, _ = server.accept()
            except socket.timeout:
                continue
            try:
                with conn:
                    conn.settimeout(CONTROL_CLIENT_TIMEOUT_S)
                    command = conn.recv(64).decode("utf-8", "replace").strip()
                    reply = _handle_control_command(dictator, command)
                    conn.sendall(reply.encode("utf-8"))
            except OSError as error:  # timeout, BrokenPipeError, ConnectionResetError
                _log(f"control client dropped: {error!r}")
    finally:
        server.close()
        if os.path.exists(path):
            os.unlink(path)


# Covers a start that times out (DEFAULT_TIMEOUT_S) plus its best-effort release.
def send_control(command: str, path: str, timeout_s: float = 2 * DEFAULT_TIMEOUT_S + 4) -> str:
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        client.settimeout(timeout_s)
        client.connect(path)
        client.sendall(command.encode("utf-8"))
        return client.recv(256).decode("utf-8", "replace")


def run_daemon(dictator: Dictator, client: BridgeClient, socket_path: str,
               stop: threading.Event | None = None, interval_s: float = POLL_INTERVAL_S):
    stop = stop or threading.Event()
    threading.Thread(target=serve_control, args=(dictator, socket_path, None, stop),
                     name="rayneo-control", daemon=True).start()

    def on_wake(event: dict) -> bool:
        """Start a Crown capture; ``False`` (busy) makes the poller retry next tick."""
        if dictator.busy:
            if dictator.mode == "crown" and dictator.wake_id != event.get("wakeID"):
                dictator.stop(wait=False)  # the bridge already ended that round
            return False
        try:
            return dictator.start_crown(event) or not dictator.busy
        except BRIDGE_ERRORS as error:
            _log(f"crown start failed: {error}")
            if not isinstance(error, BridgeHTTPError) or error.status in (502, 503, 504):
                raise
            return True

    poller = CrownPoller(client, on_wake=on_wake, on_exit=dictator.on_crown_exit)
    backoff = interval_s
    while not stop.is_set():
        try:
            poller.poll_once()
            backoff = interval_s
        except BRIDGE_ERRORS:
            backoff = min(backoff * 2, 5.0)  # bridge down: back off quietly
        stop.wait(backoff)


def _read_token(env: dict | None = None) -> str:
    env = os.environ if env is None else env
    if env.get("OPENRAYNEO_TOKEN"):
        return env["OPENRAYNEO_TOKEN"]
    path = config_dir(env) / "token"
    return path.read_text(encoding="utf-8").strip() if path.is_file() else ""


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="rayneo_dictate.py",
        description="RayNeo iO push-to-talk / Smart Crown dictation into the focused Wayland window.",
        epilog=HELP_EPILOG, formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--daemon", action="store_true", help="run Crown poller + PTT control socket")
    mode.add_argument("--toggle-ptt", action="store_true", help="toggle push-to-talk (hotkey)")
    parser.add_argument("--base-url", default=os.environ.get("OPENRAYNEO_PRIMARY_URL", DEFAULT_BASE_URL))
    parser.add_argument("--socket", default=default_socket_path())
    parser.add_argument("--language", default="en-US", help="glasses session language")
    for flag, default in (("--model", "large-v3-turbo"), ("--device", "cuda"),
                          ("--compute-type", "float16")):
        parser.add_argument(flag, default=default)
    parser.add_argument("--whisper-language", default="en", help="'' for auto-detect")
    parser.add_argument("--silence-s", type=float, default=1.2)
    parser.add_argument("--no-preload", action="store_true", help="load Whisper on first use")
    return parser


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    if args.toggle_ptt and os.path.exists(args.socket):
        try:
            print(send_control("toggle", args.socket))
            return 0
        except OSError as error:
            _log(f"daemon socket unusable ({error}); running one-shot capture")
    try:
        client = BridgeClient(args.base_url, _read_token())
    except ValueError as error:
        _log(f"invalid bridge URL: {error}")
        return 1
    transcriber = WhisperTranscriber(args.model, args.device, args.compute_type,
                                     args.whisper_language or None)
    dictator = Dictator(client, PipeWireRecorder(silence_s=args.silence_s), transcriber,
                        language=args.language)
    if args.daemon:
        if not args.no_preload:
            transcriber.preload()
        _log(f"daemon ready (socket {args.socket}, bridge {args.base_url})")
        try:
            run_daemon(dictator, client, args.socket)
        except KeyboardInterrupt:
            dictator.stop()
        return 0
    try:
        dictator.start_ptt()
    except BRIDGE_ERRORS as error:
        _log(f"virtual mic start failed: {error}")
        return 1
    dictator.wait()
    print(dictator.last_text)
    return 0


if __name__ == "__main__":
    sys.exit(main())
