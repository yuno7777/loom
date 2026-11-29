FROM python:3.12-slim

WORKDIR /app/python

RUN apt-get update && apt-get install -y --no-install-recommends curl && rm -rf /var/lib/apt/lists/*
RUN pip install --no-cache-dir uv

COPY python/pyproject.toml python/uv.lock ./
COPY python/loom_brain ./loom_brain
COPY python/loom_sdk ./loom_sdk
COPY python/loom_eval ./loom_eval
COPY configs /app/configs

RUN uv sync --frozen --no-dev

ENV HF_HOME=/root/.cache/huggingface
ENV LOOM_DEVICE=auto
EXPOSE 8000

CMD ["uv", "run", "--no-sync", "uvicorn", "loom_brain.app:app", "--host", "0.0.0.0", "--port", "8000"]
