# Finance Agent

CSV expense/portfolio analyser: totals by category with share bars, income vs spend, anomaly flags (mean+2σ outliers, >3× category average, exact duplicates), and rule-based savings suggestions (category concentration, subscriptions, food, 20% savings-rate check).

Std-only Rust (edition 2021), no external crates, no network, no API keys.
Deterministic offline mock-AI logic: the agent roles are rule-based
stand-ins behind the same interfaces a real LLM backend would use.

## Run

```sh
export PATH="$HOME/.cargo/bin:$PATH"
cargo run              # built-in sample
cargo run -- expenses.csv   # header: date,description,category,amount (negative = income)
cargo test
```

## Design

Hand-rolled quoted-CSV parser with header-detected columns; `BTreeMap` category totals; mean/σ anomaly detection; suggestions keyed off category shares.

## Plugging in a real LLM later

Keep the pipeline/roles and data types; replace the deterministic core:
swap the planner/scorer/rule functions for calls to a chat-completions
endpoint (prompt = role instructions + the same structured input, parse
JSON back into the same structs), add an HTTP client crate (e.g. `ureq`)
and read the API key from an environment variable. The CLI, rendering,
and tests around parsing/scoring stay unchanged; add a `--mock` flag to
keep the offline behaviour for tests and demos.

## License

AGPL-3.0-only. See [../LICENSE](../LICENSE).

## UI

Agent Console (Raylight design, same for all 20 tools): `cargo run --bin ui -- 7878`, then open http://127.0.0.1:7878 — see [UI.md](UI.md).
