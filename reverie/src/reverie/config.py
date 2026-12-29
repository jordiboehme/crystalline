"""Settings from environment variables, read once at start (design D9)."""

import math
from collections.abc import Callable, Mapping
from dataclasses import dataclass
from functools import cache
from pathlib import Path
from typing import Any
from urllib.parse import quote, unquote
from zoneinfo import ZoneInfo, ZoneInfoNotFoundError

import httpx2

from reverie.contract import Loop
from reverie.log import Secret, register_secret
from reverie.schedule import Schedule, parse

__all__ = [
    "ConfigError",
    "LoopSettings",
    "Secret",
    "Settings",
    "StartupError",
    "load_settings",
]


class ConfigError(Exception):
    """A setting is missing or bad; the message names the variable."""


class StartupError(Exception):
    """A start check refused: an old server, no `skills` tool, an unreachable server.

    `fields` go into the log line beside the sentence.
    """

    def __init__(self, text: str, **fields: Any) -> None:
        super().__init__(text)
        self.fields = fields


@dataclass(frozen=True)
class LoopSettings:
    loop: Loop
    schedule: str
    parsed_schedule: Schedule
    token: Secret
    domains: frozenset[str]
    max_items: int
    max_turns: int
    max_cost_usd: float | None
    model_id: str
    price_in_per_mtok: float | None
    price_out_per_mtok: float | None
    share: bool


@dataclass(frozen=True)
class Settings:
    server_url: str
    loops: dict[Loop, LoopSettings]
    schedule_tz: ZoneInfo
    poll_interval_s: int
    max_parallel: int
    label: str
    aws_region: str
    bedrock_api_key: Secret | None
    heartbeat_path: Path
    transcript: bool


def _get(env: Mapping[str, str], name: str) -> str | None:
    value = env.get(name)
    if value is None or not value.strip():
        return None
    return value.strip()


def _int(name: str, raw: str, minimum: int, maximum: int | None = None) -> int:
    try:
        value = int(raw)
    except ValueError:
        raise ConfigError(f"{name} must be a whole number, got {raw!r}") from None
    if value < minimum:
        raise ConfigError(f"{name} must be at least {minimum}, got {value}")
    if maximum is not None and value > maximum:
        raise ConfigError(f"{name} must be at most {maximum}, got {value}")
    return value


def _float(name: str, raw: str) -> float:
    """A finite number, zero or more."""
    try:
        value = float(raw)
    except ValueError:
        raise ConfigError(f"{name} must be a number, got {raw!r}") from None
    if not math.isfinite(value) or value < 0:  # refuses nan and both infinities
        raise ConfigError(f"{name} must be a finite number, not negative, got {raw!r}")
    return value


def _cap(name: str, raw: str) -> float:
    """A cost cap: a finite number above zero (a cap of 0 would stop every run at once)."""
    value = _float(name, raw)
    if value == 0:
        raise ConfigError(f"{name} must be above zero, got {raw!r}")
    return value


def _bool(name: str, raw: str) -> bool:
    # D9 names `true` and `false`; any other spelling is refused, not guessed.
    if raw == "true":
        return True
    if raw == "false":
        return False
    raise ConfigError(f"{name} must be true or false, got {raw!r}")


# automation_ctl.rs at Crystalline v0.40.2 reads `max_items` as a u32 and refuses a larger one.
MAX_ITEMS_LIMIT = 2**32 - 1
# engine automation.rs (RUNNER_MAX_BYTES) at v0.40.2: a take's runner label, trimmed, is 1 to
# 128 bytes; any other is refused as Invalid on every take.
LABEL_MAX_BYTES = 128


def _label(env: Mapping[str, str]) -> str:
    label = _get(env, "REVERIE_LABEL") or "reverie"
    if len(label.encode()) > LABEL_MAX_BYTES:
        raise ConfigError(
            f"REVERIE_LABEL must be 1 to {LABEL_MAX_BYTES} bytes, "
            f"got {len(label.encode())}"
        )
    return label


# Every token is replaced in every log line (log.register_secret); one this short would
# mangle plain words. Crystalline's agent tokens are `cag_` and 64 characters.
MIN_TOKEN_LENGTH = 8
MIN_LOGIN_LENGTH = 4


def _secret(name: str, value: str) -> str:
    """A token as read from `name`, registered for redaction; too short is refused."""
    if len(value) < MIN_TOKEN_LENGTH:
        raise ConfigError(
            f"{name} is shorter than {MIN_TOKEN_LENGTH} characters, which no real token is"
        )
    _hide(value)
    return value


def _hide(value: str, shortest: int = MIN_TOKEN_LENGTH) -> None:
    """Register a secret in every form an error could show it.

    As it is, without the spaces around it, each part of one that holds a space or a line break,
    and each of these percent-encoded. A part under `shortest` would mangle plain words.
    """
    forms = {value, value.strip(), *value.split()}
    for form in forms | {quote(f, safe="") for f in forms}:
        if len(form.strip()) >= shortest:
            register_secret(form)


# Secrets that botocore reads from the environment by itself.
_AWS_SECRETS = (
    "AWS_BEARER_TOKEN_BEDROCK",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "AWS_CONTAINER_AUTHORIZATION_TOKEN",
)


def _read_token_file(name: str, path: str) -> str:
    try:
        text = Path(path).read_text().strip()
    except OSError as e:
        raise ConfigError(f"{name} cannot be read: {e.strerror or e}") from None
    if not text:
        raise ConfigError(f"{name} names an empty file")
    return _secret(name, text)


def _token(env: Mapping[str, str], prefix: str) -> str | None:
    """`<prefix>` and `<prefix>_FILE`; the plain variable wins. Registered once read."""
    plain = _get(env, prefix)
    if plain is not None:
        return _secret(prefix, plain)
    file = _get(env, f"{prefix}_FILE")
    return _read_token_file(f"{prefix}_FILE", file) if file is not None else None


def _loop_settings(
    env: Mapping[str, str],
    loop: Loop,
    schedule: str,
    parsed_schedule: Schedule,
    shared_token: Callable[[], str | None],
) -> LoopSettings:
    up = loop.value.upper()

    def pick[T](suffix: str, parse: Callable[[str, str], T], default: T) -> T:
        # D9: the per-loop value, else the shared one, else the default.
        for name in (f"REVERIE_{up}_{suffix}", f"REVERIE_{suffix}"):
            raw = _get(env, name)
            if raw is not None:
                return parse(name, raw)
        return default

    own = _token(env, f"REVERIE_{up}_TOKEN")
    token = own if own is not None else shared_token()
    if token is None:
        raise ConfigError(
            f"REVERIE_{up}_TOKEN (or CRYSTALLINE_REMOTE_TOKEN) is required for the "
            f"{loop.value} loop"
        )

    def domains(_: str, raw: str) -> frozenset[str]:
        return frozenset(p.strip() for p in raw.split(",") if p.strip())

    def text(_: str, raw: str) -> str:
        return raw

    model_id = pick("MODEL_ID", text, "")
    if not model_id:
        raise ConfigError(f"REVERIE_{up}_MODEL_ID (or REVERIE_MODEL_ID) is required")

    return LoopSettings(
        loop=loop,
        schedule=schedule,
        parsed_schedule=parsed_schedule,
        token=Secret(token),
        domains=pick("DOMAINS", domains, frozenset[str]()),
        max_items=pick("MAX_ITEMS", lambda n, r: _int(n, r, 1, MAX_ITEMS_LIMIT), 20),
        max_turns=pick("MAX_TURNS", lambda n, r: _int(n, r, 1), 60),
        max_cost_usd=pick("MAX_COST_USD", _cap, None),
        model_id=model_id,
        price_in_per_mtok=pick("PRICE_INPUT_PER_MTOK", _float, None),
        price_out_per_mtok=pick("PRICE_OUTPUT_PER_MTOK", _float, None),
        share=pick("SHARE", _bool, True),
    )


def _hide_login(url: str) -> None:
    """Register a URL's user and password as secrets, as written and decoded.

    A log line cuts the login out of every URL by its shape as well (log.py), which is all a
    part under MIN_LOGIN_LENGTH gets: cutting `me` out of every line would spoil the words.
    """
    login = url.partition("://")[2].partition("/")[0].rpartition("@")[0]
    user, _, password = login.partition(":")
    for part in (
        login,
        unquote(login),
        user,
        unquote(user),
        password,
        unquote(password),
    ):
        _hide(part, MIN_LOGIN_LENGTH)


def load_settings(env: Mapping[str, str]) -> Settings:
    for name in _AWS_SECRETS:
        _hide(env.get(name, ""))
    url = _get(env, "CRYSTALLINE_REMOTE_URL")
    if url is None:
        raise ConfigError("CRYSTALLINE_REMOTE_URL is required")
    # Never the login of a URL, whatever is wrong with the rest of it.
    shown = url.rpartition("@")[2]
    if not url.startswith(("http://", "https://")):
        raise ConfigError(
            f"CRYSTALLINE_REMOTE_URL must be an http or https URL, got {shown!r}"
        )
    _hide_login(url)
    try:
        host = httpx2.URL(url).host
    except httpx2.InvalidURL:
        host = ""
    if not host:
        # A request to it raises `InvalidURL`, which would read as a bug and not as a setting.
        raise ConfigError(
            "CRYSTALLINE_REMOTE_URL must be a URL with a host name and, when there is one, a "
            f"port number, got {shown!r}"
        )
    url = url.rstrip("/")

    region = _get(env, "AWS_REGION")
    if region is None:
        raise ConfigError("AWS_REGION is required")

    tz_name = _get(env, "REVERIE_SCHEDULE_TZ") or "UTC"
    try:
        tz = ZoneInfo(tz_name)
    except ZoneInfoNotFoundError, ValueError, OSError:
        raise ConfigError(
            f"REVERIE_SCHEDULE_TZ is not a known time zone: {tz_name!r}"
        ) from None

    poll = _get(env, "REVERIE_POLL_INTERVAL_SECONDS")
    parallel = _get(env, "REVERIE_MAX_PARALLEL")
    transcript = _get(env, "REVERIE_TRANSCRIPT")
    heartbeat = _get(env, "REVERIE_HEARTBEAT_PATH")
    bedrock = _get(env, "AWS_BEARER_TOKEN_BEDROCK")

    # Schedules: reflect defaults to `@due` when unset, evolve to off; an empty value is off.
    schedules: dict[Loop, str] = {}
    parsed: dict[Loop, Schedule] = {}
    for loop, default in ((Loop.REFLECT, "@due"), (Loop.EVOLVE, "")):
        name = f"REVERIE_{loop.value.upper()}_SCHEDULE"
        raw = env.get(name)
        value = default if raw is None else raw.strip()
        try:
            schedule = parse(value)
        except ValueError as e:
            raise ConfigError(f"{name}: {e}") from None
        if schedule is not None:
            schedules[loop] = value
            parsed[loop] = schedule
    if not schedules:
        raise ConfigError(
            "no loop is enabled: set REVERIE_REFLECT_SCHEDULE or REVERIE_EVOLVE_SCHEDULE"
        )

    # The shared token is read only when a loop has none of its own, so a shared token file
    # nobody needs cannot fail the start. A plain shared token is registered even then: it
    # costs no read and keeps it out of every log line.
    if (plain := _get(env, "CRYSTALLINE_REMOTE_TOKEN")) is not None:
        _secret("CRYSTALLINE_REMOTE_TOKEN", plain)

    @cache
    def shared_token() -> str | None:
        return _token(env, "CRYSTALLINE_REMOTE_TOKEN")

    loops = {
        loop: _loop_settings(env, loop, schedule, parsed[loop], shared_token)
        for loop, schedule in schedules.items()
    }

    settings = Settings(
        server_url=url,
        loops=loops,
        schedule_tz=tz,
        poll_interval_s=_int("REVERIE_POLL_INTERVAL_SECONDS", poll, 1) if poll else 30,
        max_parallel=_int("REVERIE_MAX_PARALLEL", parallel, 1) if parallel else 2,
        label=_label(env),
        aws_region=region,
        bedrock_api_key=Secret(_secret("AWS_BEARER_TOKEN_BEDROCK", bedrock))
        if bedrock
        else None,
        heartbeat_path=Path(heartbeat or "/tmp/reverie-heartbeat"),
        transcript=_bool("REVERIE_TRANSCRIPT", transcript) if transcript else False,
    )
    return settings
