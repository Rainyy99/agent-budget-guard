# Agent Budget Guard

**A Soroban escrow that lets an AI agent spend on Stellar testnet inside owner-set guardrails — total budget, per-transaction cap, recipient allowlist, expiry, and a kill-switch — and records every policy-checked attempt by a registered agent, executed or rejected, as a stored on-chain receipt.**

Built for Stellar Hacks: Full Orbit. Testnet only; no real funds anywhere in this project.

## The problem

An AI agent that can pay (for APIs, data, compute, merchants) today gets one of two bad options:

1. **Full wallet keys** — a prompt-injected, looping, or compromised agent can drain the whole balance to any address.
2. **Manual approval per transaction** — safe, but it kills the autonomy that made the agent worth running, and it does not work while the owner sleeps.

Agent Budget Guard is the policy layer between them. The owner sets the guardrails once, funds an escrow, and the agent moves freely *inside* the guardrails. The contract enforces them — not a prompt, not a server the agent can talk into breaking them. And an attempt to break the guardrails does not vanish: the contract records it as a durable stored `PaymentRejected` receipt with a transaction hash the owner can audit afterwards.

## Who it is for

- **Owner** — an individual or team running one or more spending agents. Sets budget, caps, allowlist, and expiry; funds the escrow; can revoke instantly and withdraw whatever is unspent. The owner **cannot pay on the agent's behalf**: there is no owner-pay function, and the owner's signature does not satisfy agent authorization.
- **Agent** — an AI process with its own Stellar keypair. It signs every `attempt_pay` itself (`agent.require_auth()` in the contract) and pays its own transaction fees, including for rejected attempts.
- **Merchant** — an allowlisted recipient (API/data/service provider). Passive; signs nothing.
- **Auditor / owner after the fact** — reads the receipt of every policy-checked attempt by a registered agent, `PaymentExecuted` or `PaymentRejected` with its reason code.

## How it works

One contract instance per owner, holding native XLM testnet in escrow (Stellar Asset Contract). Each registered agent has a stored policy:

| Policy | Meaning | Enforced in `attempt_pay` |
|---|---|---|
| `budget_total` | Total spending ceiling for the agent | `spent + amount ≤ budget_total` |
| `funded` | XLM actually allocated to this agent in escrow | `spent + amount ≤ funded` |
| `per_tx_limit` | Maximum single payment | `amount ≤ per_tx_limit` |
| `allowlist` | Recipients the agent may pay (max 16) | `recipient ∈ allowlist` |
| `expires_at` | Unix seconds after which the agent cannot pay | `ledger.timestamp < expires_at` |
| `revoked` | Owner kill-switch, effective immediately | `revoked == false` |
| `spent` | Accumulated executed payments | updated atomically only on execution |

Two ceilings, deliberately: `budget_total` is policy ("this agent may spend at most 50 XLM"), `funded` is real money already moved into escrow for that agent. An agent cannot spend a promise that was never funded, and the owner can top up funds without changing policy, or the reverse. Per-agent accounting is the source of truth, not the contract's token balance — XLM sent directly to the contract address does not raise any agent's allowance.

### Rejected attempts are receipts, not errors

`attempt_pay` is the only path money leaves escrow to a merchant. A policy violation does **not** throw an error and does **not** move funds. The contract returns a receipt with status `Rejected`, emits a `PaymentRejected` event with a `reason_code`, and the transaction itself succeeds on the ledger — so every rejection has a durable stored receipt and a tx hash you can open in the explorer. `spent` and merchant balances do not change.

> Reading the evidence below: a rejection transaction shows as *successful* in the explorer because the contract recorded the rejection as a receipt instead of failing the transaction. The payment was rejected; the record of it is what succeeded.

Anti-spam: a `PaymentRejected` receipt is created only for a **registered agent** that signed its own attempt and paid its own fee. An unregistered address calling `attempt_pay` gets an `AgentNotFound` error with no receipt and no event, so third parties cannot forge rejection history for someone else's agent.

## Testnet evidence

- Contract ID: `CDVG5HJHAF23WMWPQOFB2FF22NIAGEVJQFA4RGDV4N4K4574KQTIWYUP` — [explorer](https://stellar.expert/explorer/testnet/contract/CDVG5HJHAF23WMWPQOFB2FF22NIAGEVJQFA4RGDV4N4K4574KQTIWYUP)
- Token: native XLM Stellar Asset Contract on testnet, derived with `stellar contract id asset --asset native --network testnet` (never hardcoded): `CDLZFC3SYJYDZT7K67VZ75HPJVIEUVNIXF47ZG2FB2RMQQVU2HHGCYSC`
- Deployed: `2026-12-26`

| Step | Result | Transaction |
|---|---|---|
| Deploy contract | — | [`24c31633ea82491c09dcad259acef734f4d99cfb8d119411880d79edb9431510`](https://stellar.expert/explorer/testnet/tx/24c31633ea82491c09dcad259acef734f4d99cfb8d119411880d79edb9431510) |
| `create_agent` (budget 50, per-tx 5 XLM) | policy stored | [`964d1ecc76651a381d1201d8113f6b4262942595c3ce3c43b0dd53b7df1f1f88`](https://stellar.expert/explorer/testnet/tx/964d1ecc76651a381d1201d8113f6b4262942595c3ce3c43b0dd53b7df1f1f88) |
| `fund_agent` 50 XLM | escrow funded | [`0c7e6d823dcf158cb9082e5cf60d6295661ed74fc1c9343b413cff390bc012fe`](https://stellar.expert/explorer/testnet/tx/0c7e6d823dcf158cb9082e5cf60d6295661ed74fc1c9343b413cff390bc012fe) |
| `attempt_pay` 3 XLM to allowlisted merchant | `PaymentExecuted`, receipt 1, remaining 47 | [`100f16d834f098c4b2a7522a247c4942498abf714b3dfc317e2a19fea55c5c8c`](https://stellar.expert/explorer/testnet/tx/100f16d834f098c4b2a7522a247c4942498abf714b3dfc317e2a19fea55c5c8c) |
| `attempt_pay` 6 XLM (over per-tx cap) | `PaymentRejected` reason **#7 `PerTxLimitExceeded`**, no funds moved | [`dfc463b6a468e48a5ac0c8090f685a9516a3e6e56ff800ea7b403447f0304829`](https://stellar.expert/explorer/testnet/tx/dfc463b6a468e48a5ac0c8090f685a9516a3e6e56ff800ea7b403447f0304829) |
| `attempt_pay` 1 XLM to non-allowlisted merchant | `PaymentRejected` reason **#6 `RecipientNotAllowed`**, no funds moved | [`789e2ac6be61643963289b0b7acecb76a4af8689867adfda910bd16c5ad4eeb9`](https://stellar.expert/explorer/testnet/tx/789e2ac6be61643963289b0b7acecb76a4af8689867adfda910bd16c5ad4eeb9) |
| `revoke_agent` (kill-switch) | agent revoked | [`1f9e1047a85552052f4db2726cd8493b41931e3f86cd39240f2b91c467df376d`](https://stellar.expert/explorer/testnet/tx/1f9e1047a85552052f4db2726cd8493b41931e3f86cd39240f2b91c467df376d) |
| `attempt_pay` 1 XLM after revoke | `PaymentRejected` reason **#3 `AgentRevoked`**, no funds moved | [`57fdee41787d168e2679662698b5efefe07d880b7693f18374efa74f931e2087`](https://stellar.expert/explorer/testnet/tx/57fdee41787d168e2679662698b5efefe07d880b7693f18374efa74f931e2087) |
| `withdraw_unspent` 47 XLM | escrow returned to owner | [`2a185ed664c5d65cca68b1109eae2b91dc62f20f933ab8ae3a5d3f2e85716594`](https://stellar.expert/explorer/testnet/tx/2a185ed664c5d65cca68b1109eae2b91dc62f20f933ab8ae3a5d3f2e85716594) |

Final state after the demo run: `spent` 3 XLM, `attempt_count` 4 (1 executed + 3 rejected), escrow empty for the agent.

## How to run

Prerequisites:

- Node.js 22+ and npm (demo CLI on `@stellar/stellar-sdk` v17; the SDK's exact minimum Node version was not stated in official docs we screened, 22+ is our tested target)
- Rust >= 1.91 with target `wasm32v1-none` (`rustup target add wasm32v1-none`)
- Stellar CLI 30.0.1 (`soroban-sdk` 30.0.0 is pinned in the workspace `Cargo.toml`)
- Internet access to Stellar testnet: RPC `https://soroban-testnet.stellar.org`, Horizon, and Friendbot (the demo funds throwaway accounts with fake testnet XLM; no real funds, no secrets in the repo — actor keypairs are generated in process memory)

Build the contract, then run the full demo on testnet:

```bash
stellar contract build
npm install
WASM_PATH=target/wasm32v1-none/release/agent_budget_guard.wasm npm run demo
```

That is the whole story in one demo command: fund owner/agent/merchants via Friendbot -> deploy a fresh contract instance owned by the demo owner -> create agent (budget 50 XLM, per-tx 5 XLM, one allowlisted merchant) -> fund escrow 50 XLM -> pay 3 XLM inside the guardrails (**executed**) -> try 6 XLM (**rejected #7**) -> try a non-allowlisted merchant (**rejected #6**) -> owner revokes -> try the previously-valid 1 XLM payment (**rejected #3**) -> withdraw the unspent 47 XLM -> read back all four stored receipts via `get_receipt`. It asserts receipt status and reason code, unchanged `spent`/balances on every rejection, merchant/stranger balance deltas to the stroop, and final `attempt_count` 4, exiting 0 only if everything matches. The final output is an Evidence block with the contract ID and every tx hash, ready to paste.

A fresh deploy per run is required, not optional: the contract owner is fixed in the constructor and receipt IDs/`attempt_count` are asserted from 1, so pointing the demo at someone else's already-used instance (including our evidence contract above) will fail owner authorization. `CONTRACT_ID` exists only for re-running against a fresh instance you deployed yourself with the demo owner — in practice, use `WASM_PATH`.

Environment variables (no secrets in the repo; see `.env.example`):

| Variable | Required | Meaning |
|---|---|---|
| `WASM_PATH` | yes, for the demo | Built contract WASM; demo deploys it via the stellar CLI (`STELLAR_BIN` to override the binary path) |
| `CONTRACT_ID` | no | Reuse a fresh instance you own instead of deploying (see caveat above) |
| `STELLAR_RPC_URL` | no | Testnet RPC endpoint, defaults to `https://soroban-testnet.stellar.org`. Only set a local forwarder URL if your network reaches testnet solely through an egress proxy that Node/CLI do not use — judges on a normal network need nothing |
| `TOKEN_SAC_ID` | no | Native XLM SAC; derived via the stellar CLI when unset |
| `WRITE_EVIDENCE` | no | Set `0` to not overwrite `deployments/testnet.json` with the run's Evidence block |

Build and test the contract:

```bash
stellar contract build
cargo test
```

## Contract interface

```text
__constructor(owner, token)
create_agent(agent, budget_total, per_tx_limit, allowlist, expires_at)   # owner
fund_agent(agent, amount) -> funded                                       # owner, rejects over-funding
revoke_agent(agent)                                                       # owner, idempotent kill-switch
withdraw_unspent(agent, amount) -> funded                                 # owner, works after revoke/expiry
attempt_pay(agent, recipient, amount, memo?) -> Receipt                   # agent-signed; policy violations return a Rejected receipt
get_agent(agent) -> AgentPolicy
get_receipt(receipt_id) -> Option<Receipt>   # stored receipt, readable after RPC event retention expires
get_owner() / get_token() / attempt_count()
```

Reason codes in `PaymentRejected` receipts (same numbering as contract errors):

| Code | Name |
|---|---|
| 3 | `AgentRevoked` |
| 4 | `PolicyExpired` |
| 5 | `InvalidAmount` |
| 6 | `RecipientNotAllowed` |
| 7 | `PerTxLimitExceeded` |
| 8 | `BudgetExceeded` |
| 9 | `InsufficientFunded` |

An unregistered agent is the one `attempt_pay` error (`AgentNotFound` #1, no receipt — anti-spam). Full interface, check order, events, and design decisions: [docs/SPEC.md](docs/SPEC.md).

## Honest limitations

- **Testnet only.** No mainnet deployment, no real funds, no contract audit. `soroban-sdk` 30 is new; treat this as a working prototype, not production custody.
- **One token per instance** (native XLM SAC). Multi-token is post-hackathon scope.
- **Allowlist max 16 recipients** per agent, set at creation (no update_policy in this scope).
- **Agent addresses are single-use:** a revoked or expired agent address cannot be recreated (`create_agent` rejects duplicates) and there is no `update_policy`, so that address is permanently unusable in this instance — changing policy means revoking and creating a *new agent address*.
- **Allowlisted recipients must be funded, existing accounts.** If the recipient account does not exist yet, the SAC transfer fails and the whole `attempt_pay` transaction fails with it, so no `PaymentRejected` receipt is stored for that case (the demo Friendbot-funds its merchants first).
- **Do not allowlist the contract itself** (or duplicate entries): a payment to the contract's own address raises `spent` while the funds stay in escrow, and the spent portion can no longer be withdrawn. That is owner self-harm when composing policy, not an agent bypass, but it is irreversible in this scope.
- **Receipt storage bound:** receipts are stored in contract storage and readable through a view function, because RPC event retention (~7 days) can expire before judging; events are the real-time feed, stored receipts plus tx hashes are the durable audit record. The spam surface is bounded by design: only a registered agent that signed its own attempt and paid its own fee creates a receipt, so flooding rejection history burns the agent's own fees and never moves escrow funds. Rate-limiting attempts is roadmap, not hackathon scope.
- **No upgrade/admin backdoor** in hackathon scope; the owner can do only what the interface above says.
- Cut from scope: `update_policy` and the strict error-throwing `pay` variant are not implemented (policy is fixed at creation; revoke + create a new agent address to change it). `memo` is accepted as `Option<String>` for off-chain correlation but not stored. Demo verified live 2026-12-26: full story exit 0, 9/9 cargo tests pass.

Roadmap: multi-token escrow, periodic/rolling budgets, per-category merchant policies, smart-account agent signers, attempt rate limits.

## Why this fits the judging criteria

- **Working product (30):** deployed on testnet with a one-command demo that runs the full story, including three on-chain rejection receipts and withdrawal of unspent funds. Evidence table above; `cargo test` covers rejection reasons 3 to 9.
- **Innovation (25):** spending guardrails enforced by contract, and every policy-checked attempt by a registered agent to break them leaves a durable stored rejection receipt — not a prompt, not a server. It records what was refused, and why.
- **Market fit (25):** the buyer is anyone giving an agent the ability to pay. Full keys vs manual approval is a real, current dilemma; today it serves allowlisted funded Stellar accounts, native XLM, up to 16 recipients per agent, and the rejected-attempt history is an audit feature owners actually want.
- **Code quality (20):** one small contract, one responsibility; stable reason codes in the spec; tested invariants (`spent ≤ funded ≤ budget_total`); structured events for indexers; the demo CLI doubles as a readable integration test.

## Team and license

Built during Stellar Hacks: Full Orbit by `<TEAM>` **[DECISION: Rainyyy/Musa — team name]**. License: `<LICENSE>` **[DECISION: Rainyyy/Musa — license]**.
