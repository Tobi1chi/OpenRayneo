#!/usr/bin/env python3
"""Route agent notifications to the RayNeo iO HUD.

Routing order:

1. ``GET {primary}/health`` with a 250 ms timeout (primary defaults to the local
   Linux bridge ``http://127.0.0.1:8765``). When ``dataChannelReady`` is true
   (or, on older Mac bridges without ``dataChannelReady``, when both
   ``bleReady`` and ``rfcommConnected`` are true), ``POST {primary}/v1/notifications``.
2. Otherwise, when BOTH ``OPENRAYNEO_FALLBACK_URL`` and a fallback token are
   configured (typically the macOS ``OpenRayneoBridge`` reached through an SSH
   reverse tunnel on ``http://127.0.0.1:8766``), ``POST`` there with the
   fallback token (1 s). A fallback URL without a token never receives data.
3. Otherwise drop silently. Every CLI mode exits 0 (fail open) so a missing
   bridge never blocks an agent.

All requests enforce an ``http://`` loopback target (``127.0.0.1``,
``localhost``, or ``[::1]`` with explicit port and no userinfo/query/path),
ignore ``http_proxy``/``https_proxy``, and refuse HTTP redirects so bearer
tokens and hook text never leave loopback (including local SSH tunnels).

Configuration (CLI flags override environment; config directory is
``$XDG_CONFIG_HOME/openrayneo``, defaulting to ``~/.config/openrayneo``):

- ``OPENRAYNEO_PRIMARY_URL`` / ``--primary-url`` (default ``http://127.0.0.1:8765``)
- ``OPENRAYNEO_TOKEN`` / ``--primary-token``, else
  ``$XDG_CONFIG_HOME/openrayneo/token`` (default ``~/.config/openrayneo/token``)
- ``OPENRAYNEO_FALLBACK_URL`` / ``--fallback-url`` (unset = no fallback)
- ``OPENRAYNEO_FALLBACK_TOKEN`` / ``--fallback-token``, else
  ``$XDG_CONFIG_HOME/openrayneo/fallback_token`` (default
  ``~/.config/openrayneo/fallback_token``; no token = no fallback)

Mac fallback via SSH reverse tunnel (run on the Mac, keep it alive with
autossh or a launchd agent; Tailscale hostnames work)::

    ssh -N -R 8766:127.0.0.1:8765 ubuntu-desktop

The Mac bridge only accepts ``Host: 127.0.0.1``/``localhost``, which the tunnel
preserves (``Host: 127.0.0.1:8766``). Copy the Mac bridge token into
``~/.config/openrayneo/fallback_token`` (or ``$XDG_CONFIG_HOME/openrayneo/fallback_token``,
mode 0600) on Ubuntu and export
``OPENRAYNEO_FALLBACK_URL=http://127.0.0.1:8766`` in the agent environment
(the shipped hook snippets deliberately leave it unset).

Hook setup (snippets live in ``hooks/``):

- Antigravity: merge ``hooks/antigravity-hooks.json`` into
  ``~/.gemini/config/hooks.json``. ``--hook antigravity`` prints ``{}`` and
  exits at once; delivery runs in a detached background process.
- Claude Code: merge ``hooks/claude-settings.json`` into ``~/.claude/settings.json``
  (``Stop`` + ``Notification``).
- Codex: merge ``hooks/codex-hooks.json`` into ``~/.codex/hooks.json`` (``Stop``).

Direct use::

    uv run python rayneo_notify.py "Build finished" "All 42 tests passed"
"""

from __future__ import annotations

import argparse
import http.client
import json
import os
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

DEFAULT_PRIMARY_URL = "http://127.0.0.1:8765"
ALLOWED_LOOPBACK_HOSTS = frozenset({"127.0.0.1", "localhost", "::1"})
MAX_TITLE_CHARS = 60
MAX_BODY_CHARS = 240
HOOK_KINDS = ("antigravity", "claude", "codex")
# Bridge down, slow, refusing, or cut off mid-response (IncompleteRead): fail open.
REQUEST_ERRORS = (urllib.error.URLError, http.client.HTTPException, OSError, TimeoutError,
                  ValueError)

HELP_EPILOG = """\
routing:
  local bridge GET /health (250 ms) -> POST /v1/notifications when
  dataChannelReady (or bleReady && rfcommConnected on older Mac bridges);
  else POST to OPENRAYNEO_FALLBACK_URL (1 s) only when a fallback token is
  also configured; else drop. Always exits 0 (fail open). Non-loopback URLs,
  proxies, and redirects are always refused.

environment ($CONFIG = $XDG_CONFIG_HOME/openrayneo, default ~/.config/openrayneo):
  OPENRAYNEO_PRIMARY_URL     primary bridge (default http://127.0.0.1:8765)
  OPENRAYNEO_TOKEN           primary token (else $CONFIG/token)
  OPENRAYNEO_FALLBACK_URL    fallback bridge, e.g. http://127.0.0.1:8766 (unset = none)
  OPENRAYNEO_FALLBACK_TOKEN  fallback token (else $CONFIG/fallback_token; required)

mac fallback (SSH reverse tunnel, run on the Mac):
  ssh -N -R 8766:127.0.0.1:8765 <ubuntu-host>
  then on Ubuntu: copy the Mac token to ~/.config/openrayneo/fallback_token
  (or $XDG_CONFIG_HOME/openrayneo/fallback_token, chmod 600) and export
  OPENRAYNEO_FALLBACK_URL=http://127.0.0.1:8766

hooks (snippets in hooks/):
  Antigravity  ~/.gemini/config/hooks.json   Stop          --hook antigravity
  Claude Code  ~/.claude/settings.json       Stop/Notification --hook claude
  Codex        ~/.codex/hooks.json           Stop          --hook codex
  --hook antigravity prints {} immediately and delivers from a detached
  background process so the agent loop is never blocked.

examples:
  rayneo_notify.py "Build finished" "All 42 tests passed"
  echo '{"hook_event_name":"Stop"}' | rayneo_notify.py --hook claude
"""


# ---------------------------------------------------------------------------
# HTTP routing
# ---------------------------------------------------------------------------


def build_notification_payload(
    title: str,
    body: str,
    *,
    app_name: str = "OpenRayneo",
    app_id: str | None = None,
    subtitle: str | None = None,
) -> dict:
    """Build a ``POST /v1/notifications`` body matching the frozen contract."""
    payload: dict = {"title": str(title), "body": str(body), "appName": str(app_name)}
    if app_id is not None:
        payload["appId"] = str(app_id)
    if subtitle is not None:
        payload["subtitle"] = str(subtitle)
    return payload


class _NoRedirectHandler(urllib.request.HTTPRedirectHandler):
    """Refuse 3xx so the bearer token never follows a redirect off loopback."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None  # urllib then raises HTTPError(code)


def build_loopback_opener() -> urllib.request.OpenerDirector:
    """Opener that ignores ``*_proxy`` environment variables and refuses redirects."""
    return urllib.request.build_opener(urllib.request.ProxyHandler({}), _NoRedirectHandler())


_OPENER = build_loopback_opener()


def validate_loopback_base_url(base_url: str) -> str:
    """Validate and normalize an ``http://`` loopback bridge base URL.

    Allows ``127.0.0.1``, ``localhost``, and ``[::1]`` with an explicit port
    (supporting both the local bridge and local SSH reverse tunnels), and
    rejects remote hosts, non-HTTP schemes, userinfo, paths, queries, and
    fragments before any token or notification body is sent.
    """
    if (
        not isinstance(base_url, str)
        or not base_url
        or any(c.isspace() or ord(c) < 0x20 or ord(c) == 0x7F for c in base_url)
    ):
        raise ValueError("bridge URL must be a non-empty http loopback URL without whitespace")
    parts = urllib.parse.urlsplit(base_url)
    try:
        port = parts.port
    except ValueError as err:
        raise ValueError(f"invalid bridge URL port: {err}") from None
    if (
        parts.scheme != "http"
        or parts.hostname not in ALLOWED_LOOPBACK_HOSTS
        or port is None
        or not (1 <= port <= 65535)
        or parts.username is not None
        or parts.password is not None
        or parts.path not in ("", "/")
        or parts.query
        or parts.fragment
    ):
        raise ValueError(
            "bridge URL must be http://127.0.0.1:PORT, http://localhost:PORT, or http://[::1]:PORT"
        )
    host = f"[{parts.hostname}]" if ":" in parts.hostname else parts.hostname
    return f"http://{host}:{port}"


def _request_json(method: str, base_url: str, path: str, *, token: str = "",
                  payload: dict | None = None, timeout_s: float) -> tuple[int, dict]:
    normalized_base = validate_loopback_base_url(base_url)
    data = None
    headers = {"Accept": "application/json"}
    if payload is not None:
        data = json.dumps(payload).encode("utf-8")
        headers["Content-Type"] = "application/json"
    if token:
        headers["Authorization"] = f"Bearer {token}"
    request = urllib.request.Request(normalized_base + path, data=data, method=method,
                                     headers=headers)
    try:
        with _OPENER.open(request, timeout=timeout_s) as response:
            raw = response.read()
            status = response.status
    except urllib.error.HTTPError as error:
        error.close()
        raise
    parsed = json.loads(raw) if raw else {}
    return status, parsed if isinstance(parsed, dict) else {}


def health_ready(base_url: str, timeout_s: float = 0.25) -> bool:
    """Return True when ``GET /health`` reports a usable data channel.

    Uses transport-agnostic ``dataChannelReady`` when present; falls back to
    ``bleReady and rfcommConnected`` for older macOS bridges that omit it.
    """
    try:
        _, health = _request_json("GET", base_url, "/health", timeout_s=timeout_s)
    except REQUEST_ERRORS:
        return False
    if "dataChannelReady" in health:
        return bool(health["dataChannelReady"])
    return bool(health.get("bleReady") and health.get("rfcommConnected"))


def post_notification(base_url: str, token: str, payload: dict, timeout_s: float) -> bool:
    """POST one notification; True on any 2xx response, False on error."""
    try:
        status, _ = _request_json(
            "POST", base_url, "/v1/notifications",
            token=token, payload=payload, timeout_s=timeout_s,
        )
    except REQUEST_ERRORS:
        return False
    return 200 <= status < 300


def route_notification(
    title: str,
    body: str,
    *,
    app_name: str = "OpenRayneo",
    app_id: str | None = None,
    subtitle: str | None = None,
    primary_url: str = DEFAULT_PRIMARY_URL,
    primary_token: str = "",
    fallback_url: str | None = None,
    fallback_token: str | None = None,
    primary_timeout_s: float = 0.25,
    fallback_timeout_s: float = 1.0,
) -> str:
    """Deliver a HUD notification; returns ``"local"``, ``"fallback"`` or ``"dropped"``.

    ``primary_timeout_s`` bounds the health probe; the local POST itself gets at
    least 1 s because the bridge answers only after queueing the BLE frame. The
    fallback is tried only when both ``fallback_url`` and ``fallback_token`` are
    set, so an unconfigured fallback port never receives notification text.
    """
    payload = build_notification_payload(
        title, body, app_name=app_name, app_id=app_id, subtitle=subtitle
    )
    if primary_url and health_ready(primary_url, primary_timeout_s):
        if post_notification(primary_url, primary_token, payload, max(primary_timeout_s, 1.0)):
            return "local"
    if fallback_url and fallback_token and fallback_token.strip():
        if post_notification(fallback_url, fallback_token, payload, fallback_timeout_s):
            return "fallback"
    return "dropped"


# ---------------------------------------------------------------------------
# Configuration
# ---------------------------------------------------------------------------


def config_dir(env: dict | None = None) -> Path:
    """``$XDG_CONFIG_HOME/openrayneo``, else ``~/.config/openrayneo`` (as the daemon)."""
    env = os.environ if env is None else env
    xdg = env.get("XDG_CONFIG_HOME")
    if xdg:
        return Path(xdg) / "openrayneo"
    home = env.get("HOME")
    return (Path(home) if home else Path.home()) / ".config" / "openrayneo"


def _read_token_file(name: str, env: dict | None = None) -> str:
    path = config_dir(env) / name
    try:
        return path.read_text(encoding="utf-8").strip()
    except OSError:
        return ""


def resolve_config(args: argparse.Namespace | None = None,
                   env: dict | None = None) -> dict:
    """Resolve URLs and tokens from CLI flags, environment, then token files."""
    env = os.environ if env is None else env

    def pick(flag: str, key: str) -> str | None:
        value = getattr(args, flag, None) if args is not None else None
        return value if value else (env.get(key) or None)

    return {
        "primary_url": pick("primary_url", "OPENRAYNEO_PRIMARY_URL") or DEFAULT_PRIMARY_URL,
        "primary_token": pick("primary_token", "OPENRAYNEO_TOKEN")
        or _read_token_file("token", env),
        "fallback_url": pick("fallback_url", "OPENRAYNEO_FALLBACK_URL"),
        "fallback_token": pick("fallback_token", "OPENRAYNEO_FALLBACK_TOKEN")
        or _read_token_file("fallback_token", env) or None,
    }


# ---------------------------------------------------------------------------
# Hook payload parsing
# ---------------------------------------------------------------------------


def _clip(text: object, limit: int) -> str:
    value = " ".join(str(text or "").split())
    return value if len(value) <= limit else value[: limit - 1].rstrip() + "\u2026"


def _project_name(payload: dict) -> str:
    paths = payload.get("workspacePaths")
    candidate = paths[0] if isinstance(paths, list) and paths else payload.get("cwd")
    return Path(str(candidate)).name if candidate else ""


def _titled(agent: str, payload: dict) -> str:
    project = _project_name(payload)
    return _clip(f"{agent} \u00b7 {project}" if project else agent, MAX_TITLE_CHARS)


def parse_hook_payload(kind: str, payload: dict) -> dict | None:
    """Map an agent hook stdin payload to notification kwargs, or None to skip.

    Returns ``{"title", "body", "app_name", "app_id"}``.
    """
    if not isinstance(payload, dict):
        payload = {}
    if kind == "antigravity":
        reason = str(payload.get("terminationReason") or "")
        if reason == "USER_CANCELED":
            return None
        if payload.get("error") or reason == "ERROR":
            body = "Error: " + str(payload.get("error") or reason)
        else:
            prompt = _clip(payload.get("lastUserInput"), MAX_BODY_CHARS - 6)
            body = f"Done: {prompt}" if prompt else "Turn finished"
        return {"title": _titled("Antigravity", payload), "body": _clip(body, MAX_BODY_CHARS),
                "app_name": "Antigravity", "app_id": "com.google.antigravity"}
    if kind == "claude":
        event = str(payload.get("hook_event_name") or "Stop")
        if event == "Notification":
            title = _clip(payload.get("title") or _titled("Claude Code", payload), MAX_TITLE_CHARS)
            body = _clip(payload.get("message") or "Needs your attention", MAX_BODY_CHARS)
        elif event == "SubagentStop":
            return None
        else:
            title = _titled("Claude Code", payload)
            body = _clip(payload.get("last_assistant_message") or "Turn finished", MAX_BODY_CHARS)
        return {"title": title, "body": body, "app_name": "Claude Code",
                "app_id": "com.anthropic.claude-code"}
    if kind == "codex":
        message = payload.get("last_assistant_message") or payload.get("last-assistant-message")
        return {"title": _titled("Codex", payload),
                "body": _clip(message or "Turn finished", MAX_BODY_CHARS),
                "app_name": "Codex", "app_id": "com.openai.codex"}
    raise ValueError(f"unknown hook kind: {kind}")


def read_hook_stdin(stream=None) -> dict:
    """Parse hook JSON from stdin; malformed or empty input yields ``{}``."""
    stream = sys.stdin if stream is None else stream
    try:
        raw = stream.read()
    except (OSError, ValueError):
        return {}
    if not raw or not raw.strip():
        return {}
    try:
        parsed = json.loads(raw)
    except ValueError:
        return {}
    return parsed if isinstance(parsed, dict) else {}


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def spawn_detached_delivery(notice: dict, config: dict, popen=subprocess.Popen):
    """Start a detached child that runs direct-mode delivery for ``notice``.

    URLs travel on argv; tokens travel through the child environment so they do
    not appear in ``ps`` output.
    """
    argv = [sys.executable, os.path.abspath(__file__), "--quiet",
            "--app-name", notice["app_name"], "--primary-url", config["primary_url"]]
    if notice.get("app_id"):
        argv += ["--app-id", notice["app_id"]]
    if config.get("fallback_url"):
        argv += ["--fallback-url", config["fallback_url"]]
    argv += ["--", notice["title"], notice["body"]]
    env = dict(os.environ)
    env["OPENRAYNEO_TOKEN"] = config.get("primary_token") or ""
    if config.get("fallback_token"):
        env["OPENRAYNEO_FALLBACK_TOKEN"] = config["fallback_token"]
    else:
        env.pop("OPENRAYNEO_FALLBACK_TOKEN", None)
    return popen(
        argv,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        start_new_session=True,
        close_fds=True,
        env=env,
    )


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="rayneo_notify.py",
        description="Send a notification to the RayNeo iO HUD (local bridge, then Mac tunnel).",
        epilog=HELP_EPILOG,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    parser.add_argument("title", nargs="?", help="notification title")
    parser.add_argument("body", nargs="?", default="", help="notification body")
    parser.add_argument("--hook", choices=HOOK_KINDS, help="read an agent hook payload from stdin")
    parser.add_argument("--app-name", default="OpenRayneo")
    parser.add_argument("--app-id")
    parser.add_argument("--subtitle")
    parser.add_argument("--primary-url", help="default $OPENRAYNEO_PRIMARY_URL or :8765")
    parser.add_argument("--primary-token", help="default $OPENRAYNEO_TOKEN or token file")
    parser.add_argument("--fallback-url", help="default $OPENRAYNEO_FALLBACK_URL")
    parser.add_argument("--fallback-token", help="default $OPENRAYNEO_FALLBACK_TOKEN or file")
    parser.add_argument("--quiet", action="store_true", help="do not print the route result")
    return parser


def run_hook(kind: str, config: dict, stdin=None, stdout=None, popen=subprocess.Popen) -> int:
    stdout = sys.stdout if stdout is None else stdout
    payload = read_hook_stdin(stdin)
    try:
        notice = parse_hook_payload(kind, payload)
    except (TypeError, ValueError):
        notice = None
    if kind == "antigravity":
        if notice is not None:
            try:
                spawn_detached_delivery(notice, config, popen=popen)
            except OSError:
                pass
        stdout.write("{}")
        stdout.flush()
        return 0
    if notice is not None:
        route_notification(
            notice["title"], notice["body"], app_name=notice["app_name"],
            app_id=notice["app_id"], primary_url=config["primary_url"],
            primary_token=config["primary_token"], fallback_url=config["fallback_url"],
            fallback_token=config["fallback_token"],
        )
    return 0


def main(argv: list[str] | None = None) -> int:
    args = build_parser().parse_args(argv)
    config = resolve_config(args)
    if args.hook:
        return run_hook(args.hook, config)
    if not args.title:
        build_parser().print_usage(sys.stderr)
        return 0
    started = time.monotonic()
    result = route_notification(
        args.title, args.body or "", app_name=args.app_name, app_id=args.app_id,
        subtitle=args.subtitle, primary_url=config["primary_url"],
        primary_token=config["primary_token"], fallback_url=config["fallback_url"],
        fallback_token=config["fallback_token"],
    )
    if not args.quiet:
        print(f"{result} ({(time.monotonic() - started) * 1000:.0f} ms)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
