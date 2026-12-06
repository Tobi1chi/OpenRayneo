"""Audio capture, speech-to-text and Wayland paste backends for ``rayneo_dictate``.

Stdlib-only at import time; ``faster_whisper`` and ``numpy`` load lazily on the
first transcription. ``rayneo_dictate`` re-exports every public name here.
"""

from __future__ import annotations

import array
import io
import json
import math
import os
import select
import shutil
import subprocess
import threading
import time
from typing import Callable

CHANNEL1_NODE = "openrayneo.channel1"
SAMPLE_RATE = 16000
PIPE_POLL_S = 0.1
KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_V = 29, 42, 47
TERMINAL_WM_CLASSES = frozenset({
    "gnome-terminal-server", "org.gnome.terminal", "org.gnome.ptyxis", "ptyxis",
    "org.gnome.console", "kgx", "kitty", "alacritty", "foot", "footclient",
    "org.wezfurlong.wezterm", "wezterm", "com.mitchellh.ghostty", "ghostty",
    "tilix", "com.gexperts.tilix", "konsole", "org.kde.konsole", "xterm",
    "terminator", "com.raggesilver.blackbox", "blackbox", "warp", "dev.warp.warp",
})


# --- Wayland paste ---


def _default_runner(cmd: list[str], input: bytes | None = None) -> str:
    # wl-copy forks a clipboard server that keeps inherited pipes open, so only
    # capture output for query commands (gdbus).
    capture = subprocess.PIPE if cmd[0] == "gdbus" else subprocess.DEVNULL
    result = subprocess.run(cmd, input=input, stdout=capture, stderr=subprocess.DEVNULL,
                            check=True, timeout=5)
    return (result.stdout or b"").decode("utf-8", "replace")


def paste_keystroke(is_terminal: bool) -> list[str]:
    keys = [KEY_LEFTCTRL, KEY_LEFTSHIFT, KEY_V] if is_terminal else [KEY_LEFTCTRL, KEY_V]
    return ["ydotool", "key"] + [f"{k}:1" for k in keys] + [f"{k}:0" for k in reversed(keys)]


def paste_text(text: str, is_terminal: bool = False,
               runner: Callable[..., object] = _default_runner) -> list[list[str]]:
    """Copy ``text`` with ``wl-copy`` and send Ctrl+Shift+V (terminal) or Ctrl+V.

    Returns the commands issued; ``runner(cmd, input=bytes|None)`` executes them.
    """
    if not text:
        return []
    copy_cmd = ["wl-copy", "--type", "text/plain;charset=utf-8"]
    runner(copy_cmd, input=text.encode("utf-8"))
    key_cmd = paste_keystroke(is_terminal)
    runner(key_cmd, input=None)
    return [copy_cmd, key_cmd]


def is_terminal_wm_class(wm_class: str | None) -> bool:
    return bool(wm_class) and wm_class.strip().lower() in TERMINAL_WM_CLASSES


def parse_window_calls_output(output: str) -> str | None:
    """Extract the focused ``wm_class`` from Window Calls ``List`` gdbus output."""
    start, end = output.find("["), output.rfind("]")
    if start < 0 or end <= start:
        return None
    try:
        windows = json.loads(output[start:end + 1])
    except ValueError:
        return None
    for window in windows if isinstance(windows, list) else []:
        if isinstance(window, dict) and window.get("focus"):
            return window.get("wm_class") or window.get("wm_class_instance")
    return None


def focused_window_is_terminal(runner: Callable[..., object] = _default_runner,
                               env: dict | None = None) -> bool:
    """Detect a focused terminal on GNOME Wayland (Window Calls extension)."""
    env = os.environ if env is None else env
    mode = (env.get("RAYNEO_PASTE_MODE") or "").lower()
    if mode in ("terminal", "standard"):
        return mode == "terminal"
    try:
        output = runner(["gdbus", "call", "--session", "--dest", "org.gnome.Shell",
                         "--object-path", "/org/gnome/Shell/Extensions/Windows",
                         "--method", "org.gnome.Shell.Extensions.Windows.List"], input=None)
    except (OSError, subprocess.SubprocessError):
        return False
    return is_terminal_wm_class(parse_window_calls_output(str(output or "")))


# --- PipeWire recorder ---


def pcm_rms(chunk: bytes) -> float:
    samples = array.array("h")
    samples.frombytes(chunk[: len(chunk) - len(chunk) % 2])
    if not samples:
        return 0.0
    return math.sqrt(sum(s * s for s in samples) / len(samples)) / 32768.0


def pipe_reader(stream, poll_s: float = PIPE_POLL_S) -> Callable[[int], bytes | None]:
    """Return ``read(n)`` that waits at most ``poll_s`` for data.

    ``read`` returns ``None`` when nothing arrived in time (so the caller can
    re-check its stop conditions), ``b""`` at EOF, else up to ``n`` bytes.
    Streams without a real file descriptor (test doubles) fall back to
    ``stream.read``.
    """
    try:
        fd = stream.fileno()
    except (AttributeError, OSError, ValueError, io.UnsupportedOperation):
        return stream.read
    if not isinstance(fd, int) or isinstance(fd, bool) or fd < 0:
        return stream.read

    def read(n: int) -> bytes | None:
        ready, _, _ = select.select([fd], [], [], poll_s)
        return os.read(fd, n) if ready else None

    return read


def stop_process(proc, timeout_s: float = 2.0):
    """Terminate ``proc``, escalate to ``kill``, and always reap it."""
    proc.terminate()  # no-op for an already-reaped Popen
    try:
        proc.wait(timeout=timeout_s)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=timeout_s)


class PipeWireRecorder:
    """Capture s16le mono PCM from ``openrayneo.channel1`` via pw-record/parecord.

    ``record(stop_event)`` returns when ``stop_event`` is set (key release /
    Crown exit), after ``silence_s`` of silence following speech, or at ``max_s``.
    A recorder that stays alive without emitting PCM is still interrupted within
    ``PIPE_POLL_S`` because reads never block longer than that.
    """

    def __init__(self, target: str = CHANNEL1_NODE, rate: int = SAMPLE_RATE,
                 silence_rms: float = 0.01, silence_s: float = 1.2, max_s: float = 120.0,
                 backend: str | None = None, popen=subprocess.Popen):
        self.target, self.rate = target, rate
        self.silence_rms, self.silence_s, self.max_s = silence_rms, silence_s, max_s
        self.backend = backend or ("pw-record" if shutil.which("pw-record") else "parecord")
        self.popen = popen

    def command(self) -> list[str]:
        if self.backend == "parecord":
            return ["parecord", f"--device={self.target}", "--raw", "--format=s16le",
                    f"--rate={self.rate}", "--channels=1", "--latency-msec=50"]
        return ["pw-record", "--target", self.target, "--rate", str(self.rate),
                "--channels", "1", "--format", "s16", "--latency", "50ms", "--raw", "-"]

    def record_stream(self, read: Callable[[int], bytes | None],
                      stop_event: threading.Event) -> bytes:
        chunk_bytes = int(self.rate * 0.1) * 2  # 100 ms
        captured = bytearray()
        heard_speech, silent_for, started = False, 0.0, time.monotonic()
        while not stop_event.is_set() and time.monotonic() - started < self.max_s:
            chunk = read(chunk_bytes)
            if chunk is None:  # no PCM within the poll window; re-check stop/max
                continue
            if not chunk:
                break
            captured.extend(chunk)
            seconds = len(chunk) / 2 / self.rate
            if pcm_rms(chunk) >= self.silence_rms:
                heard_speech, silent_for = True, 0.0
            elif heard_speech:
                silent_for += seconds
                if silent_for >= self.silence_s:
                    break
        return bytes(captured[: len(captured) - len(captured) % 2])

    def record(self, stop_event: threading.Event) -> bytes:
        proc = self.popen(self.command(), stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        try:
            return self.record_stream(pipe_reader(proc.stdout), stop_event)
        finally:
            stop_process(proc)
            if proc.stdout is not None:
                proc.stdout.close()


# --- faster-whisper transcriber (lazy, persistent) ---


def _preload_cuda_libs() -> None:
    """Preload PyPI nvidia-cublas/cudnn wheels when system CUDA 12 libs are absent."""
    import ctypes
    import glob
    import importlib.util

    for pkg in ("nvidia.cublas", "nvidia.cudnn"):
        spec = importlib.util.find_spec(pkg)
        for loc in (spec.submodule_search_locations or ()) if spec else ():
            for path in sorted(glob.glob(os.path.join(loc, "lib", "lib*.so*"))):
                try:
                    ctypes.CDLL(path, mode=ctypes.RTLD_GLOBAL)
                except OSError:
                    pass


class WhisperTranscriber:
    """Persistent CUDA faster-whisper model, loaded on first use (or ``preload``)."""

    def __init__(self, model: str = "large-v3-turbo", device: str = "cuda",
                 compute_type: str = "float16", language: str | None = "en"):
        self.model_name, self.device = model, device
        self.compute_type, self.language = compute_type, language
        self._model = None
        self._lock = threading.Lock()

    def preload(self):
        with self._lock:
            if self._model is None:
                if self.device != "cpu":
                    _preload_cuda_libs()
                from faster_whisper import WhisperModel  # lazy: optional dependency
                self._model = WhisperModel(self.model_name, device=self.device,
                                           compute_type=self.compute_type)
            return self._model

    def transcribe(self, pcm: bytes, rate: int = SAMPLE_RATE) -> str:
        if len(pcm) < rate * 2 // 4:  # < 250 ms of audio
            return ""
        import numpy as np  # lazy: optional dependency
        model = self.preload()
        audio = np.frombuffer(pcm, dtype=np.int16).astype(np.float32) / 32768.0
        segments, _ = model.transcribe(audio, language=self.language, beam_size=5,
                                       vad_filter=True, condition_on_previous_text=False)
        return " ".join(s.text.strip() for s in segments).strip()
