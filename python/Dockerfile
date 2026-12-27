# syntax=docker/dockerfile:1.7
# Lean CPU-only Fast-First Control Plane image (zero PyTorch/CUDA bloat; <250 MB)
FROM python:3.12-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends curl \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 loom \
    && useradd --system --uid 10001 --gid loom --home-dir /app --shell /usr/sbin/nologin loom \
    && pip install --no-cache-dir uv

WORKDIR /app/python

COPY python/pyproject.toml ./
COPY python/loom_brain ./loom_brain
COPY python/loom_sdk ./loom_sdk
COPY python/loom_eval ./loom_eval
COPY configs /app/configs

# Install lean Fast-First base dependencies (no nvidia-*/torch wheels)
RUN uv pip install --system --no-cache . \
    && chown -R loom:loom /app

ENV LOOM_ROUTING_MODE=fast_first
ENV LOOM_DEVICE=cpu
ENV LOOM_LOG_FORMAT=json
USER loom:loom
EXPOSE 8000

CMD ["uvicorn", "loom_brain.app:app", "--host", "0.0.0.0", "--port", "8000"]
