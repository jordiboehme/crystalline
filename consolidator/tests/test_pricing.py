"""Prices for the cost cap: genai-prices' bundled data first, then CONSOLIDATOR_PRICE_*."""

from dataclasses import replace
from decimal import Decimal

import pytest
from pydantic_ai.usage import RunUsage

from consolidator import pricing
from consolidator.config import ConfigError, LoopSettings
from consolidator.contract import Loop
from consolidator.log import Secret
from consolidator.schedule import parse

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
    assert "CONSOLIDATOR_MAX_COST_USD" in str(e.value)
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
