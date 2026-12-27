# loom-sdk

Lightweight, zero-ML Python client for the **Loom LLM Inference Gateway** (`httpx` + `pydantic` only; `<5 MB` install footprint with zero PyTorch or Transformers dependencies).

## Quickstart

```python
from loom_sdk import LoomClient

with LoomClient("http://127.0.0.1:8080", api_key="sk-loom-...") as client:
    resp = client.chat("What is the capital of Japan?", temperature=0.0)
    print(resp.content, resp.loom.tier, resp.loom.cache, resp.loom.actual_cost_usd)
```

## OpenAI SDK Drop-In Interop

```python
from loom_sdk import create_openai_client

oai = create_openai_client("http://127.0.0.1:8080", api_key="sk-loom-...")
completion = oai.chat.completions.create(
    model="auto",
    messages=[{"role": "user", "content": "Hello!"}],
)
```
