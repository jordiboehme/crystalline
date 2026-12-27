"""Prices for the cost cap: genai-prices' bundled data first, then REVERIE_PRICE_*."""

import json
from dataclasses import replace
from decimal import Decimal
from pathlib import Path
from typing import Any

import pytest
from pydantic_ai.usage import RequestUsage, RunUsage

from reverie import pricing
from reverie.config import ConfigError, LoopSettings
from reverie.contract import Loop
from reverie.log import Secret
from reverie.schedule import parse

KNOWN = "eu.anthropic.claude-sonnet-5-5"
UNKNOWN = "eu.example.unknown-model-1"


def settings(**overrides: object) -> LoopSettings:
    schedule = parse("@due")
    assert schedule is not None
    base = LoopSettings(
        loop=Loop.REFLECT,
        schedule="@due",
        parsed_schedule=schedule,
        token=Secret("agent-token"),
        domains=frozenset(),
        max_items=20,
        max_turns=60,
        max_cost_usd=None,
        model_id=KNOWN,
        price_in_per_mtok=None,
        price_out_per_mtok=None,
        share=True,
    )
    return replace(base, **overrides)  # pyright: ignore[reportArgumentType]


def test_known_model_has_a_price_from_genai_prices():
    price = pricing.price_for(KNOWN, settings())
    assert price is not None
    # $2.20 in, $11 out per Mtok for a regional Bedrock Sonnet 5.5 in the bundled data.
    cost = price.cost(RunUsage(input_tokens=1_000_000, output_tokens=1_000_000))
    assert cost == Decimal("13.2")


@pytest.mark.parametrize("where", ["us", "eu", "global"])
@pytest.mark.parametrize("family", ["sonnet", "opus"])
def test_the_newest_models_have_a_price(where: str, family: str):
    model = f"{where}.anthropic.claude-{family}-5-6"
    price = pricing.price_for(model, settings(model_id=model))
    assert price is not None
    usage = RequestUsage(input_tokens=1000, output_tokens=100, cache_read_tokens=600)
    assert price.cost(usage) > 0


@pytest.mark.parametrize("where", ["us", "global"])
@pytest.mark.parametrize(
    "usage",
    [
        RequestUsage(input_tokens=1_000_000),
        RequestUsage(output_tokens=1_000_000),
        RequestUsage(input_tokens=1_000_000, cache_read_tokens=1_000_000),
        RequestUsage(input_tokens=1_000_000, cache_write_tokens=1_000_000),
    ],
)
def test_sonnet_5_6_costs_the_same_as_sonnet_5_5(where: str, usage: RequestUsage):
    costs: list[Decimal] = []
    for version in ("5-5", "5-6"):
        model = f"{where}.anthropic.claude-sonnet-{version}"
        price = pricing.price_for(model, settings(model_id=model))
        assert price is not None
        costs.append(price.cost(usage))
    assert costs[0] == costs[1] > 0


def test_known_model_ignores_own_prices():
    s = settings(price_in_per_mtok=1.0, price_out_per_mtok=1.0)
    price = pricing.price_for(KNOWN, s)
    assert price is not None
    assert price.cost(RunUsage(input_tokens=1_000_000)) == Decimal("2.2")


def test_unknown_model_uses_own_prices():
    s = settings(model_id=UNKNOWN, price_in_per_mtok=3.0, price_out_per_mtok=15.0)
    price = pricing.price_for(UNKNOWN, s)
    assert price is not None
    usage = RunUsage(input_tokens=1_000_000, output_tokens=100_000)
    assert price.cost(usage) == Decimal(3) + Decimal("1.5")


def test_own_prices_price_cache_reads_and_writes():
    # input_tokens includes the cache tokens (pydantic_ai.usage.UsageBase.input_tokens).
    s = settings(model_id=UNKNOWN, price_in_per_mtok=10.0, price_out_per_mtok=0.0)
    price = pricing.price_for(UNKNOWN, s)
    assert price is not None
    usage = RunUsage(
        input_tokens=1_000_000, cache_read_tokens=500_000, cache_write_tokens=200_000
    )
    # 300k uncached at $10, 500k read at 10 % ($0.50), 200k written at 125 % ($2.50).
    assert price.cost(usage) == Decimal(3) + Decimal("0.5") + Decimal("2.5")


def test_unknown_model_without_own_prices_has_none():
    assert pricing.price_for(UNKNOWN, settings(model_id=UNKNOWN)) is None
    half = settings(model_id=UNKNOWN, price_in_per_mtok=1.0)
    assert pricing.price_for(UNKNOWN, half) is None


def test_cap_with_unknown_model_and_no_price_refuses():
    s = settings(model_id=UNKNOWN, max_cost_usd=5.0)
    with pytest.raises(ConfigError) as e:
        pricing.require_price_if_capped(s)
    assert "REVERIE_MAX_COST_USD" in str(e.value)
    assert UNKNOWN in str(e.value)


def test_cap_with_a_price_or_no_cap_starts():
    pricing.require_price_if_capped(settings(max_cost_usd=5.0))
    pricing.require_price_if_capped(settings(model_id=UNKNOWN))
    pricing.require_price_if_capped(
        settings(
            model_id=UNKNOWN,
            max_cost_usd=5.0,
            price_in_per_mtok=1.0,
            price_out_per_mtok=1.0,
        )
    )


# --- the meter of a run ----------------------------------------------------


def test_a_meter_adds_up_tokens_and_cost():
    price = pricing.price_for(KNOWN, settings())
    meter = pricing.Meter()
    assert (meter.requests, meter.cost, meter.cost_error) == (0, Decimal(0), None)
    for _ in range(2):
        meter.add(
            RequestUsage(
                input_tokens=1000,
                output_tokens=100,
                cache_read_tokens=600,
                cache_write_tokens=300,
            ),
            price,
        )
    assert (meter.requests, meter.input_tokens, meter.output_tokens) == (2, 2000, 200)
    assert (meter.cache_read_tokens, meter.cache_write_tokens) == (1200, 600)
    # Per answer: 100 uncached at $2.20, 600 read at $0.11, 300 written at $2.75, 100 out at $11.
    assert meter.cost == 2 * Decimal("0.002211") and meter.cost_error is None


def test_a_meter_prices_each_answer_alone():
    # Haiku 5.5 on Bedrock costs 5x above 100k input tokens of one request.
    model = "eu.anthropic.claude-haiku-5-5"
    price = pricing.price_for(model, settings(model_id=model))
    assert price is not None
    usage = RequestUsage(input_tokens=60_000)
    meter = pricing.Meter()
    meter.add(usage, price)
    meter.add(usage, price)
    assert meter.cost == 2 * price.cost(usage)
    assert meter.cost < price.cost(RequestUsage(input_tokens=120_000))


def test_one_answer_without_a_price_makes_the_cost_unknown():
    price = pricing.price_for(KNOWN, settings())
    meter = pricing.Meter()
    meter.add(RequestUsage(input_tokens=1000), None)
    meter.add(RequestUsage(input_tokens=1000), price)
    assert (meter.requests, meter.input_tokens) == (2, 2000)
    assert meter.cost_error == "no price known for the model"


def test_an_answer_that_told_no_usage_makes_the_cost_unknown():
    price = pricing.price_for(KNOWN, settings())
    meter = pricing.Meter()
    meter.add(RequestUsage(unmeasured_requests=1), price)
    assert meter.requests == 1
    assert meter.cost_error == "no token counts in the answer"
    assert meter.report(KNOWN) == [{"model": KNOWN, "billing": "api"}]
    # One answer with counts: the sum of what is known is sent.
    meter.add(RequestUsage(input_tokens=1000, output_tokens=50), price)
    [entry] = meter.report(KNOWN)
    assert (entry["input"], entry["output"]) == (1000, 50)
    assert "cost_microusd" not in entry


def test_a_price_that_fails_names_the_types_and_never_the_text(
    monkeypatch: pytest.MonkeyPatch,
):
    def broken(_self: pricing.Price, _usage: object) -> Decimal:
        try:
            raise KeyError("PLANTED")
        except KeyError as e:
            raise RuntimeError("PLANTED") from e

    monkeypatch.setattr(pricing.Price, "cost", broken)
    meter = pricing.Meter()
    with pytest.raises(RuntimeError):
        meter.add(RequestUsage(input_tokens=1000), pricing.Price(KNOWN))
    assert (meter.requests, meter.input_tokens) == (1, 1000)
    assert meter.cost_error == "pricing failed (RuntimeError > KeyError)"


@pytest.mark.parametrize(
    ("requests", "cost", "error", "text"),
    [
        (0, "0", None, "no cost"),
        (3, "0.4249", None, "about $0.42"),
        (3, "12", None, "about $12.00"),
        (3, "0.01", None, "about $0.01"),
        (3, "0.0099", None, "under $0.01"),
        (3, "0", None, "about $0.00"),
        (3, "0.42", "no price known for the model", "cost unknown"),
    ],
)
def test_a_cost_reads_in_a_sentence(
    requests: int, cost: str, error: str | None, text: str
) -> None:
    meter = pricing.Meter(requests=requests, cost=Decimal(cost), cost_error=error)
    assert meter.cost_text() == text


# --- what a run reports to the server ----------------------------------------

# Shared with Crystalline's own test (reverie_drift.rs). A cost is read as the number written,
# never as a float.
USAGES: list[dict[str, Any]] = json.loads(
    (Path(__file__).parent / "fixtures" / "run-outcomes.json").read_text("utf-8"),
    parse_float=Decimal,
)["usages"]


@pytest.mark.parametrize(
    "case", [c for c in USAGES if c["meter"] is not None], ids=lambda c: c["name"]
)
def test_the_report_of_a_shared_case(case: dict[str, Any]) -> None:
    sent = case["sent"]
    model = sent[0]["model"] if sent else KNOWN
    assert pricing.Meter(**case["meter"]).report(model) == sent
