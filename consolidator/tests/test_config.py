from pathlib import Path
from zoneinfo import ZoneInfo

import pytest

from consolidator import log
from consolidator.config import ConfigError, Secret, load_settings
from consolidator.contract import Loop

BASE = {
    "CRYSTALLINE_REMOTE_URL": "https://c.example/",
    "CRYSTALLINE_REMOTE_TOKEN": "cag_shared",
    "CONSOLIDATOR_MODEL_ID": "eu.anthropic.claude-sonnet-5-5",
    "AWS_REGION": "eu-central-1",
}


@pytest.fixture(autouse=True)
def _clean_secrets() -> None:
    log.clear_secrets()


def test_defaults() -> None:
    s = load_settings(BASE)
    assert set(s.loops) == {Loop.REFLECT}
    r = s.loops[Loop.REFLECT]
    assert r.schedule == "@due"
    assert r.max_items == 20
    assert r.max_turns == 60
    assert r.share is True
    assert r.max_cost_usd is None
    assert r.domains == frozenset()
    assert s.poll_interval_s == 30
    assert s.max_parallel == 2
    assert s.label == "consolidator"
    assert s.schedule_tz == ZoneInfo("UTC")
    assert s.server_url == "https://c.example"
    assert s.bedrock_api_key is None
    assert s.heartbeat_path == Path("/tmp/consolidator-heartbeat")
    assert s.transcript is False
    assert s.aws_region == "eu-central-1"


def test_per_loop_overrides_shared() -> None:
    env = {
        **BASE,
        "CONSOLIDATOR_MAX_ITEMS": "10",
        "CONSOLIDATOR_EVOLVE_MAX_ITEMS": "5",
        "CONSOLIDATOR_EVOLVE_SCHEDULE": "0 3 * * *",
    }
    s = load_settings(env)
    assert s.loops[Loop.REFLECT].max_items == 10
    assert s.loops[Loop.EVOLVE].max_items == 5
    assert s.loops[Loop.EVOLVE].schedule == "0 3 * * *"


def test_domains_and_other_per_loop() -> None:
    env = {
        **BASE,
        "CONSOLIDATOR_DOMAINS": "a, b",
        "CONSOLIDATOR_EVOLVE_SCHEDULE": "@due",
        "CONSOLIDATOR_EVOLVE_DOMAINS": "c",
        "CONSOLIDATOR_EVOLVE_SHARE": "false",
        "CONSOLIDATOR_EVOLVE_MODEL_ID": "m2",
        "CONSOLIDATOR_MAX_COST_USD": "1.5",
    }
    s = load_settings(env)
    assert s.loops[Loop.REFLECT].domains == frozenset({"a", "b"})
    assert s.loops[Loop.EVOLVE].domains == frozenset({"c"})
    assert s.loops[Loop.EVOLVE].share is False
    assert s.loops[Loop.EVOLVE].model_id == "m2"
    assert s.loops[Loop.REFLECT].model_id == BASE["CONSOLIDATOR_MODEL_ID"]
    assert s.loops[Loop.EVOLVE].max_cost_usd == 1.5


def test_token_file(tmp_path: Path) -> None:
    f = tmp_path / "tok"
    f.write_text("cag_file\n")
    env = {k: v for k, v in BASE.items() if k != "CRYSTALLINE_REMOTE_TOKEN"}
    env["CRYSTALLINE_REMOTE_TOKEN_FILE"] = str(f)
    s = load_settings(env)
    assert s.loops[Loop.REFLECT].token.reveal() == "cag_file"


def test_unreadable_token_file_names_variable(tmp_path: Path) -> None:
    env = {k: v for k, v in BASE.items() if k != "CRYSTALLINE_REMOTE_TOKEN"}
    env["CRYSTALLINE_REMOTE_TOKEN_FILE"] = str(tmp_path / "missing")
    with pytest.raises(ConfigError, match="CRYSTALLINE_REMOTE_TOKEN_FILE"):
        load_settings(env)


def test_loop_token_replaces_shared() -> None:
    env = {
        **BASE,
        "CONSOLIDATOR_EVOLVE_SCHEDULE": "@due",
        "CONSOLIDATOR_EVOLVE_TOKEN": "cag_evolve",
    }
    s = load_settings(env)
    assert s.loops[Loop.REFLECT].token.reveal() == "cag_shared"
    assert s.loops[Loop.EVOLVE].token.reveal() == "cag_evolve"


def test_shared_token_required_unless_each_loop_has_one() -> None:
    env = {k: v for k, v in BASE.items() if k != "CRYSTALLINE_REMOTE_TOKEN"}
    with pytest.raises(ConfigError, match="CRYSTALLINE_REMOTE_TOKEN"):
        load_settings(env)
    env["CONSOLIDATOR_REFLECT_TOKEN"] = "cag_reflect"
    env["CONSOLIDATOR_EVOLVE_SCHEDULE"] = "@due"
    with pytest.raises(ConfigError, match="CONSOLIDATOR_EVOLVE_TOKEN"):
        load_settings(env)
    env["CONSOLIDATOR_EVOLVE_TOKEN"] = "cag_evolve"
    s = load_settings(env)
    assert s.loops[Loop.EVOLVE].token.reveal() == "cag_evolve"


def test_disabled_loop_needs_no_token() -> None:
    env = {k: v for k, v in BASE.items() if k != "CRYSTALLINE_REMOTE_TOKEN"}
    env["CONSOLIDATOR_REFLECT_SCHEDULE"] = ""
    env["CONSOLIDATOR_EVOLVE_SCHEDULE"] = "0 3 * * *"
    env["CONSOLIDATOR_EVOLVE_TOKEN"] = "cag_evolve"
    assert set(load_settings(env).loops) == {Loop.EVOLVE}


def test_no_loop_enabled_refused() -> None:
    with pytest.raises(ConfigError) as e:
        load_settings({**BASE, "CONSOLIDATOR_REFLECT_SCHEDULE": ""})
    assert "CONSOLIDATOR_REFLECT_SCHEDULE" in str(e.value)
    assert "CONSOLIDATOR_EVOLVE_SCHEDULE" in str(e.value)


@pytest.mark.parametrize(
    ("name", "value"),
    [
        ("CONSOLIDATOR_MAX_PARALLEL", "0"),
        ("CONSOLIDATOR_POLL_INTERVAL_SECONDS", "x"),
        ("CONSOLIDATOR_SCHEDULE_TZ", "Mars/Olympus"),
        ("CONSOLIDATOR_SHARE", "maybe"),
        ("CRYSTALLINE_REMOTE_URL", "ftp://x"),
        ("CONSOLIDATOR_MAX_ITEMS", "-1"),
        ("CONSOLIDATOR_REFLECT_MAX_TURNS", "abc"),
        ("CONSOLIDATOR_MAX_COST_USD", "-2"),
        ("CONSOLIDATOR_TRANSCRIPT", "yes"),
    ],
)
def test_bad_values_name_the_variable(name: str, value: str) -> None:
    with pytest.raises(ConfigError, match=name):
        load_settings({**BASE, name: value})


@pytest.mark.parametrize(
    "name", ["CRYSTALLINE_REMOTE_URL", "CONSOLIDATOR_MODEL_ID", "AWS_REGION"]
)
def test_required_variables(name: str) -> None:
    env = {k: v for k, v in BASE.items() if k != name}
    with pytest.raises(ConfigError, match=name):
        load_settings(env)


def test_price_variables_parse() -> None:
    env = {
        **BASE,
        "CONSOLIDATOR_PRICE_INPUT_PER_MTOK": "2.2",
        "CONSOLIDATOR_REFLECT_PRICE_OUTPUT_PER_MTOK": "11",
    }
    r = load_settings(env).loops[Loop.REFLECT]
    assert r.price_in_per_mtok == 2.2
    assert r.price_out_per_mtok == 11.0


def test_bedrock_key_and_heartbeat_and_transcript() -> None:
    env = {
        **BASE,
        "AWS_BEARER_TOKEN_BEDROCK": "bk_secret",
        "CONSOLIDATOR_HEARTBEAT_PATH": "/run/hb",
        "CONSOLIDATOR_TRANSCRIPT": "true",
    }
    s = load_settings(env)
    assert isinstance(s.bedrock_api_key, Secret)
    assert s.bedrock_api_key.reveal() == "bk_secret"
    assert s.heartbeat_path == Path("/run/hb")
    assert s.transcript is True
    assert (
        load_settings({**BASE, "AWS_BEARER_TOKEN_BEDROCK": ""}).bedrock_api_key is None
    )


def test_secret_never_printed(capsys: pytest.CaptureFixture[str]) -> None:
    s = load_settings({**BASE, "AWS_BEARER_TOKEN_BEDROCK": "bk_secret"})
    text = repr(s) + str(s)
    assert "cag_shared" not in text
    assert "bk_secret" not in text
    log.event("x", detail="cag_shared and bk_secret")
    out = capsys.readouterr().out
    assert "cag_shared" not in out
    assert "bk_secret" not in out


@pytest.mark.parametrize("value", ["TRUE", "False", "True"])
def test_booleans_are_lower_case_only(value: str) -> None:
    # D9 names `true` and `false`; any other spelling is refused, not guessed.
    with pytest.raises(ConfigError, match="CONSOLIDATOR_SHARE"):
        load_settings({**BASE, "CONSOLIDATOR_SHARE": value})


def test_unused_shared_token_file_is_not_read(tmp_path: Path) -> None:
    env = {k: v for k, v in BASE.items() if k != "CRYSTALLINE_REMOTE_TOKEN"}
    env["CRYSTALLINE_REMOTE_TOKEN_FILE"] = str(tmp_path / "missing")
    env["CONSOLIDATOR_REFLECT_TOKEN"] = "cag_reflect"
    s = load_settings(env)
    assert s.loops[Loop.REFLECT].token.reveal() == "cag_reflect"


def test_unused_shared_token_is_still_redacted(
    capsys: pytest.CaptureFixture[str],
) -> None:
    load_settings({**BASE, "CONSOLIDATOR_REFLECT_TOKEN": "cag_reflect"})
    log.event("x", detail="cag_shared")
    assert "cag_shared" not in capsys.readouterr().out


def test_loop_token_file(tmp_path: Path) -> None:
    f = tmp_path / "evolve"
    f.write_text("cag_evolve_file\n")
    env = {
        **BASE,
        "CONSOLIDATOR_EVOLVE_SCHEDULE": "@due",
        "CONSOLIDATOR_EVOLVE_TOKEN_FILE": str(f),
    }
    s = load_settings(env)
    assert s.loops[Loop.EVOLVE].token.reveal() == "cag_evolve_file"
    assert s.loops[Loop.REFLECT].token.reveal() == "cag_shared"


def test_plain_token_wins_over_its_file(tmp_path: Path) -> None:
    f = tmp_path / "evolve"
    f.write_text("cag_from_file\n")
    env = {
        **BASE,
        "CONSOLIDATOR_EVOLVE_SCHEDULE": "@due",
        "CONSOLIDATOR_EVOLVE_TOKEN": "cag_plain_value",
        "CONSOLIDATOR_EVOLVE_TOKEN_FILE": str(f),
    }
    assert load_settings(env).loops[Loop.EVOLVE].token.reveal() == "cag_plain_value"


def test_loop_tokens_never_printed(capsys: pytest.CaptureFixture[str]) -> None:
    env = {
        **BASE,
        "CONSOLIDATOR_REFLECT_TOKEN": "cag_reflect",
        "CONSOLIDATOR_EVOLVE_SCHEDULE": "@due",
        "CONSOLIDATOR_EVOLVE_TOKEN": "cag_evolve",
    }
    s = load_settings(env)
    text = repr(s) + str(s)
    log.event("x", detail="cag_reflect cag_evolve")
    out = capsys.readouterr().out
    for token in ("cag_reflect", "cag_evolve"):
        assert token not in text
        assert token not in out


@pytest.mark.parametrize(
    ("name", "value"),
    [
        ("CONSOLIDATOR_MAX_COST_USD", "inf"),
        ("CONSOLIDATOR_MAX_COST_USD", "0"),
        ("CONSOLIDATOR_PRICE_INPUT_PER_MTOK", "inf"),
        ("CONSOLIDATOR_REFLECT_PRICE_OUTPUT_PER_MTOK", "-inf"),
    ],
)
def test_cost_values_are_finite_and_a_cap_is_above_zero(name: str, value: str) -> None:
    with pytest.raises(ConfigError, match=name):
        load_settings({**BASE, name: value})


@pytest.mark.parametrize(
    "name",
    [
        "CRYSTALLINE_REMOTE_TOKEN",
        "CONSOLIDATOR_REFLECT_TOKEN",
        "AWS_BEARER_TOKEN_BEDROCK",
    ],
)
def test_a_token_too_short_to_redact_safely_is_refused(name: str) -> None:
    # Every token is replaced in every log line; a 3-letter one would mangle plain words.
    with pytest.raises(ConfigError, match=name):
        load_settings({**BASE, name: "abc"})


@pytest.mark.parametrize(
    "label",
    ["x" * 128, "é" * 64, "  " + "x" * 128 + "  "],
    ids=["128-ascii", "64-two-byte", "space-around"],
)
def test_a_label_of_up_to_128_bytes_is_kept(label: str) -> None:
    # Crystalline trims the runner label and keeps 1 to 128 bytes (engine automation.rs:
    # RUNNER_MAX_BYTES at v0.40.2); the space around it is not counted.
    assert load_settings({**BASE, "CONSOLIDATOR_LABEL": label}).label == label.strip()


@pytest.mark.parametrize(
    "label",
    ["x" * 129, "é" * 65, "é" * 64 + "x"],
    ids=["129-ascii", "65-two-byte", "129-mixed"],
)
def test_a_label_over_128_bytes_is_refused(label: str) -> None:
    # Every take would be refused as Invalid, beat after beat, with the pod still live.
    with pytest.raises(ConfigError, match="CONSOLIDATOR_LABEL must be 1 to 128 bytes"):
        load_settings({**BASE, "CONSOLIDATOR_LABEL": label})


@pytest.mark.parametrize(
    "name", ["CONSOLIDATOR_MAX_ITEMS", "CONSOLIDATOR_EVOLVE_MAX_ITEMS"]
)
def test_max_items_above_what_the_server_reads_is_refused(name: str) -> None:
    # automation_ctl.rs reads max_items as a u32 and refuses a larger number on every prompt.
    env = {**BASE, "CONSOLIDATOR_EVOLVE_SCHEDULE": "0 3 * * *"}
    assert load_settings({**env, name: "4294967295"})
    with pytest.raises(ConfigError, match=f"{name} must be at most 4294967295"):
        load_settings({**env, name: "4294967296"})
