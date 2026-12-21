"""No test reaches a real model: a request to one raises."""

import pydantic_ai.models

pydantic_ai.models.ALLOW_MODEL_REQUESTS = False
