"""Prices for the cost cap (design D5).

genai-prices' bundled data (0.4.0) is asked first, with the provider `bedrock` (it matches the
provider `aws`); prices are never fetched (`update_in_background` is never called). For a model
it does not know, `CONSOLIDATOR_PRICE_INPUT_PER_MTOK` and `CONSOLIDATOR_PRICE_OUTPUT_PER_MTOK`
are used.
"""

from dataclasses import dataclass
from decimal import Decimal

from genai_prices import calc_price
from genai_prices.data_snapshot import get_snapshot
from pydantic_ai.usage import RequestUsage, RunUsage

from consolidator.config import ConfigError, LoopSettings

PROVIDER = "bedrock"
_MTOK = Decimal(1_000_000)
# Claude's cache prices relative to its input price, for the configured prices only: a cache
# read costs 10 % of the input price and a (5-minute) cache write 125 %. With genai-prices'
# data the model's own cache prices are used.
CACHE_READ_RATIO = Decimal("0.1")
CACHE_WRITE_RATIO = Decimal("1.25")


@dataclass(frozen=True)
class Price:
    """How a run's usage is priced: genai-prices for `model_id`, or the configured prices."""

    model_id: str
    own_input_per_mtok: Decimal | None = None
    own_output_per_mtok: Decimal | None = None

    def cost(self, usage: RequestUsage | RunUsage) -> Decimal:
        """The usage's cost in USD."""
        if self.own_input_per_mtok is None or self.own_output_per_mtok is None:
            return calc_price(usage, self.model_id, provider_id=PROVIDER).total_price
        # Assumes Bedrock's `input_tokens` include the cache reads and writes, as Pydantic AI
        # normalises them (pydantic_ai.usage.UsageBase); the live check (Task 12) must confirm it.
        read = usage.cache_read_tokens
        written = usage.cache_write_tokens
        uncached = max(usage.input_tokens - read - written, 0)
        price_in = self.own_input_per_mtok
        input_cost = (
            uncached * price_in
            + read * price_in * CACHE_READ_RATIO
            + written * price_in * CACHE_WRITE_RATIO
        )
        return (input_cost + usage.output_tokens * self.own_output_per_mtok) / _MTOK


def _known(model_id: str) -> bool:
    try:
        get_snapshot().find_provider_model(model_id, None, PROVIDER, None)
    except LookupError:
        return False
    return True


def price_for(model_id: str, settings: LoopSettings) -> Price | None:
    """genai-prices' price for `model_id`, else the configured prices, else `None`."""
    if _known(model_id):
        return Price(model_id)
    price_in, price_out = settings.price_in_per_mtok, settings.price_out_per_mtok
    if price_in is None or price_out is None:
        return None
    return Price(model_id, Decimal(str(price_in)), Decimal(str(price_out)))


def require_price_if_capped(settings: LoopSettings) -> None:
    """Refuse to start a loop that has a cost cap and no price for its model."""
    if settings.max_cost_usd is None:
        return
    if price_for(settings.model_id, settings) is not None:
        return
    up = settings.loop.value.upper()
    raise ConfigError(
        f"CONSOLIDATOR_MAX_COST_USD (or CONSOLIDATOR_{up}_MAX_COST_USD) caps the "
        f"{settings.loop.value} loop, but no price is known for the model "
        f"{settings.model_id!r}: set CONSOLIDATOR_PRICE_INPUT_PER_MTOK and "
        "CONSOLIDATOR_PRICE_OUTPUT_PER_MTOK"
    )
