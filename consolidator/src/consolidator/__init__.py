"""Runs Crystalline's reflect and evolve loops with Pydantic AI on Amazon Bedrock."""

import os

# Before any pydantic_ai import: no daily version check against info.pydantic.dev and no
# banner (pydantic_ai/_version_check.py:51, pydantic_ai/_display.py:313 at 2.82.0; both read
# only whether the variable is set). The only outbound calls are Bedrock and Crystalline.
os.environ.setdefault("PYDANTIC_AI_NO_VERSION_CHECK", "1")
os.environ.setdefault("PYDANTIC_AI_NO_BANNER", "1")
