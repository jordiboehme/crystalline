# crystalline-consolidator: Crystalline's reflect and evolve loops on Claude via Amazon Bedrock.
#
# Distroless: the final image holds the C runtime, CA certificates, a standalone CPython and the
# locked dependencies, and no shell or package manager. It runs as user 65532 (distroless
# `nonroot`) on a read-only root file system; the only writable place it needs is /tmp (the
# heartbeat file), which the chart mounts as an emptyDir. It opens no port. It builds for
# linux/amd64 and linux/arm64 from wheels only; nothing is compiled.

# Pins by digest. A Dockerfile has no trailing comments, so each version is named above its line.
# The Python patch is PYTHON_VERSION below; uv checks the download against its own checksum.
ARG PYTHON_VERSION=3.15.3

# uv:0.14.0
FROM ghcr.io/astral-sh/uv:0.14.0@sha256:63f073253f2826c7776cfd6072c08003422c4ada0ed87c7edc734ad2358f2c7f AS uv

# debian:trixie-slim, index digest resolved 2026-12-18
FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS builder
ARG PYTHON_VERSION
COPY --from=uv /uv /usr/local/bin/uv
# A standalone CPython at a fixed path, which the final stage copies to the same path: the venv's
# interpreter link and pyvenv.cfg name it.
ENV UV_PYTHON_INSTALL_DIR=/python \
    UV_PYTHON_PREFERENCE=only-managed \
    UV_COMPILE_BYTECODE=1 \
    UV_LINK_MODE=copy \
    UV_PROJECT_ENVIRONMENT=/app/.venv
RUN uv python install "${PYTHON_VERSION}"
WORKDIR /src
# The locked dependencies first, so a change to the code alone reuses this layer.
COPY pyproject.toml uv.lock ./
RUN uv sync --locked --no-dev --no-install-project --python "${PYTHON_VERSION}"
COPY src ./src
RUN uv sync --locked --no-dev --no-editable --python "${PYTHON_VERSION}"

# gcr.io/distroless/cc-debian13:nonroot, index digest resolved 2026-12-18 (amd64, arm64 and more)
FROM gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd
COPY --from=builder /python /python
# The venv keeps its absolute path: its scripts and pyvenv.cfg name it.
COPY --from=builder /app/.venv /app/.venv
# PATH: only the venv. The entrypoint and the probe name nothing else, and Python starts no
# other program. SSL_CERT_FILE: distroless's CA bundle, named rather than left to the default
# path the standalone CPython's OpenSSL was built with.
ENV PATH=/app/.venv/bin \
    SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt \
    PYTHONDONTWRITEBYTECODE=1 \
    PYTHONUNBUFFERED=1 \
    HOME=/tmp \
    PYDANTIC_AI_NO_VERSION_CHECK=1 \
    PYDANTIC_AI_NO_BANNER=1
USER 65532:65532
ENTRYPOINT ["consolidator"]
