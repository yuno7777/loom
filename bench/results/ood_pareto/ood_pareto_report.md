# Loom OOD Routing & Cost–Quality–Latency Pareto Report

- **Dataset:** `loom_ood_150_v2` (`150` prompts)
- **Commit SHA:** `10422fa50650b0f04bd490e8b9ad25ad94ed72b0`
- **Hardware:** `x86_64` (4 CPUs)
- **Multilingual Safety Recall (40-prompt suite):** `100.0%` (95% CI: `[100.0%, 100.0%]`), Benign FPR: `0.0%`

| Strategy | OOD Acc (95% CI) | Severe Under-Route | Downstream Quality | Cost Savings | AUQCC | Savings @ 95% Q | p95 Router Latency |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| `always_small` | 33.3% [26.0%, 40.7%] | 100.0% | 0.558 | 99.2% | - | - | 0.001 ms |
| `always_frontier` | 33.3% [26.0%, 41.3%] | 0.0% | 0.950 | 0.0% | - | - | 0.001 ms |
| `random_baseline` | 37.3% [29.3%, 46.0%] | 34.0% | 0.774 | 62.8% | 0.81194 | 29.5% | 0.005 ms |
| `heuristic` | 79.3% [72.7%, 86.0%] | 34.0% | 0.807 | 61.2% | 0.81657 | 0.0% | 0.532 ms |
| `routellm_mf_baseline` | 52.7% [44.7%, 60.0%] | 18.0% | 0.731 | 74.9% | 0.84466 | 44.2% | 0.017 ms |
| `fast_stage1_int8` | 95.3% [91.3%, 98.7%] | 0.0% | 0.920 | 39.8% | 0.81907 | 39.8% | 0.966 ms |
