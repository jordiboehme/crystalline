"""Prices for the cost cap (design D5), and the meter of what a run used.

genai-prices' bundled data (0.4.1) is asked first, with the provider `bedrock` (it matches the
provider `aws`); prices are never fetched (`update_in_background` is never called). For a model
it does not know, `REVERIE_PRICE_INPUT_PER_MTOK` and `REVERIE_PRICE_OUTPUT_PER_MTOK`
are used.
"""

from dataclasses import dataclass
from decimal import ROUND_HALF_UP, Decimal
from typing import Any

from genai_prices import calc_price
from genai_prices.data_snapshot import get_snapshot
from pydantic_ai.usage import RequestUsage, RunUsage

from reverie import failure
from reverie.config import ConfigError, LoopSettings

PROVIDER = "bedrock"
_MTOK = Decimal(1_000_000)
# Claude's cache prices relative to its input price, for the configured prices only: a cache
# read costs 10 % of the input price and a (5-minute) cache write 125 %. The newest models take
# 5 % for a read, so there the cost comes out too high, never too low. With genai-prices' data
# the model's own cache prices are used.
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
        # `input_tokens` include the cache reads and writes: Bedrock tells them apart, and
        # Pydantic AI adds them up (pydantic_ai.usage.UsageBase; genai-prices' extractor).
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


# Why the cost of a run is unknown, as its log line says it.
NO_PRICE = "no price known for the model"
NO_COUNTS = "no token counts in the answer"


def pricing_failed(e: Exception) -> str:
    """The reason for a price that raised: the types only, never the library's text."""
    *_, (_, types) = failure.chain(e)
    return f"pricing failed ({types})"


@dataclass
class Meter:
    """What one run used so far, the sum over the model's answers.

    `run.py` makes it and reads it, because a stop or a lost lease cancels the agent, whose
    result is lost then. A request without an answer is not in it.
    """

    requests: int = 0
    unmeasured: int = 0
    """The answers among them without token counts."""
    input_tokens: int = 0
    """With the cache reads and writes."""
    output_tokens: int = 0
    cache_read_tokens: int = 0
    cache_write_tokens: int = 0
    cost: Decimal = Decimal(0)
    """In USD, of the answers that had a price."""
    cost_error: str | None = None
    """Why `cost` does not hold every answer, the first reason; None while it does."""
    no_price: str = NO_PRICE
    """The reason for an answer that is added without a price."""

    def add(self, usage: RequestUsage, price: Price | None) -> None:
        """Count one answer; raises what the pricing raises, with the tokens counted.

        Each answer is priced alone: a price tier (genai-prices `TieredPrices`, by the input
        tokens of one request, as on Bedrock's Haiku 5.5 above 100k) must not apply to the
        whole run.
        """
        self.requests += 1
        if usage.unmeasured_requests:
            self.unmeasured += 1
        self.input_tokens += usage.input_tokens
        self.output_tokens += usage.output_tokens
        self.cache_read_tokens += usage.cache_read_tokens
        self.cache_write_tokens += usage.cache_write_tokens
        error = None
        try:
            if price is None:
                error = self.no_price
            else:
                self.cost += price.cost(usage)
                if usage.unmeasured_requests:
                    # Priced as if it had used nothing.
                    error = NO_COUNTS
        except Exception as e:
            error = pricing_failed(e)
            raise
        finally:
            self.cost_error = self.cost_error or error

    def report(self, model_id: str) -> list[dict[str, Any]]:
        """The `usage` of the run record: an entry for the run's one model, none without an
        answer. `input` is without the cached tokens. When one answer had no token counts, the
        tokens are left out, as `crystalline` does it: a part of a sum would look like the
        whole one. The cost is in millionths of a US dollar, left out when it is unknown.
        """
        if self.requests == 0:
            return []
        # Bedrock is paid per call.
        entry: dict[str, Any] = {"model": model_id, "billing": "api"}
        if self.unmeasured == 0:
            read, written = self.cache_read_tokens, self.cache_write_tokens
            entry["input"] = max(self.input_tokens - read - written, 0)
            entry["output"] = self.output_tokens
            entry["cache_read"] = read
            entry["cache_write"] = written
        if self.cost_error is None:
            millionths = (self.cost * _MTOK).to_integral_value(rounding=ROUND_HALF_UP)
            entry["cost_microusd"] = int(millionths)
        return [entry]

    def cost_text(self) -> str:
        """The cost in the words of a log sentence."""
        if self.cost_error is not None:
            return "cost unknown"
        if self.requests == 0:
            return "no cost"
        if 0 < self.cost < Decimal("0.01"):
            return "under $0.01"
        return f"about ${self.cost:.2f}"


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
        f"REVERIE_MAX_COST_USD (or REVERIE_{up}_MAX_COST_USD) caps the "
        f"{settings.loop.value} loop, but no price is known for the model "
        f"{settings.model_id!r}: set REVERIE_PRICE_INPUT_PER_MTOK and "
        "REVERIE_PRICE_OUTPUT_PER_MTOK"
    )
