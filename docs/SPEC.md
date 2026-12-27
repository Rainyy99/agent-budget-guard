# Agent Budget Guard — specification summary

Built for Stellar Hacks: Full Orbit. Testnet only; no real funds.

## Design

One Soroban contract instance per owner, escrow in native XLM (Stellar
Asset Contract). Per-agent policy: `budget_total` (policy ceiling),
`funded` (real escrow allocated), `per_tx_limit`, `allowlist` (max 16),
`expires_at`, `revoked` kill-switch, `spent` updated atomically only on
execution. Per-agent accounting is the source of truth, not the
contract token balance.

`attempt_pay` is the only path money leaves escrow to a merchant. The
agent signs with its own keypair (`agent.require_auth()`, agent !=
owner, agent pays its own fees). A policy violation is **not** an error:
the contract stores a `PaymentRejected` receipt with a reason code,
emits the event, moves no funds, and the transaction succeeds on the
ledger with a permanent tx hash. Receipts are stored in persistent
storage keyed `Receipt(receipt_id)` and read back via
`get_receipt(receipt_id) -> Option<Receipt>` (None outside
1..=attempt_count), because RPC event retention (~7 days) can expire
before judging. Anti-spam: receipts only for registered agents signing
their own attempts; unregistered callers get `AgentNotFound` with no
receipt.

## Locked interface

```text
__constructor(owner, token)
create_agent(agent, budget_total, per_tx_limit, allowlist, expires_at)   # owner
fund_agent(agent, amount) -> funded                                       # owner, rejects over-funding
revoke_agent(agent)                                                       # owner, idempotent
withdraw_unspent(agent, amount) -> funded                                 # owner, works after revoke/expiry
attempt_pay(agent, recipient, amount, memo?) -> Receipt                   # agent-signed
get_agent(agent) -> AgentPolicy
get_receipt(receipt_id) -> Option<Receipt>
get_owner() / get_token() / attempt_count()
```

Reason codes: 3 `AgentRevoked`, 4 `PolicyExpired`, 5 `InvalidAmount`,
6 `RecipientNotAllowed`, 7 `PerTxLimitExceeded`, 8 `BudgetExceeded`,
9 `InsufficientFunded`. Amounts are i128 stroops (7 decimals).

## Demo story (one command)

`stellar contract build`, `npm install`, then
`WASM_PATH=target/wasm32v1-none/release/agent_budget_guard.wasm npm run demo`:
Friendbot actors (owner, agent, allowlisted merchant, stranger) ->
deploy a fresh instance (owner fixed in constructor, so reuse of a
used instance fails authorization) ->
create_agent budget 50 / per-tx 5 XLM -> fund 50 -> attempt 3 executed
-> attempt 6 rejected #7 -> attempt 1 to stranger rejected #6 ->
revoke -> attempt 1 rejected #3 -> withdraw unspent 47 -> read back
4 receipts via `get_receipt` -> Evidence block. Exit 0 only if all
asserts match (receipt statuses/reasons, balances, attempt_count).

Toolchain pins: soroban-sdk 30.0.0, Stellar CLI 30.0.1, Rust >= 1.91
(`wasm32v1-none`), `@stellar/stellar-sdk` v17, Node 22+ demo target.
