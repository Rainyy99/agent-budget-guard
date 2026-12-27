#![no_std]
//! Agent Budget Guard — Soroban escrow that lets an AI agent spend inside
//! owner-set guardrails, recording every attempt as an on-chain receipt.
//!
//! One instance per owner, escrow in a single token (native XLM SAC on
//! testnet). Per-agent policy: budget_total (policy ceiling), funded (real
//! escrow allocated), per_tx_limit, allowlist (max 16), expires_at,
//! revoked kill-switch, spent. `attempt_pay` is agent-signed
//! (`agent.require_auth()`, agent != owner); a policy violation is not an
//! error — it stores a `PaymentRejected` receipt with a reason code, emits
//! the event, moves no funds, and the tx succeeds on-ledger with a
//! permanent hash. Receipts live in persistent storage `Receipt(id)` and
//! are read back via `get_receipt(id) -> Option<Receipt>`.

use soroban_sdk::{
    contract, contracterror, contractevent, contractimpl, contracttype, token, Address, Env,
    String, Vec,
};

const MAX_ALLOWLIST: u32 = 16;
const TTL_THRESHOLD: u32 = 50_000;
const TTL_EXTEND: u32 = 100_000;

#[contracterror]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Error {
    AgentNotFound = 1,
    AgentAlreadyExists = 2,
    AgentRevoked = 3,
    PolicyExpired = 4,
    InvalidAmount = 5,
    RecipientNotAllowed = 6,
    PerTxLimitExceeded = 7,
    BudgetExceeded = 8,
    InsufficientFunded = 9,
    AllowlistTooLarge = 10,
    WithdrawExceedsUnspent = 11,
    NotOwner = 12,
}

#[contracttype]
#[derive(Clone)]
pub enum DataKey {
    Owner,
    Token,
    AttemptCount,
    Agent(Address),
    Receipt(u64),
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct AgentPolicy {
    pub budget_total: i128,
    pub funded: i128,
    pub spent: i128,
    pub per_tx_limit: i128,
    pub allowlist: Vec<Address>,
    pub expires_at: u64,
    pub revoked: bool,
}

#[contracttype]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaymentStatus {
    Executed,
    Rejected,
}

#[contracttype]
#[derive(Clone, Debug, PartialEq)]
pub struct Receipt {
    pub receipt_id: u64,
    pub status: PaymentStatus,
    pub reason_code: u32,
    pub agent: Address,
    pub recipient: Address,
    pub amount: i128,
    pub budget_remaining: i128,
    pub ledger_timestamp: u64,
}

#[contractevent]
pub struct PaymentExecuted {
    #[topic]
    pub agent: Address,
    #[topic]
    pub recipient: Address,
    pub receipt_id: u64,
    pub amount: i128,
    pub budget_remaining: i128,
}

#[contractevent]
pub struct PaymentRejected {
    #[topic]
    pub agent: Address,
    #[topic]
    pub recipient: Address,
    pub receipt_id: u64,
    pub amount: i128,
    pub reason_code: u32,
    pub budget_remaining: i128,
}

#[contractevent]
pub struct AgentCreated {
    #[topic]
    pub agent: Address,
    pub budget_total: i128,
    pub per_tx_limit: i128,
    pub expires_at: u64,
}

#[contractevent]
pub struct AgentFunded {
    #[topic]
    pub agent: Address,
    pub amount: i128,
    pub funded: i128,
}

#[contractevent]
pub struct AgentRevoked {
    #[topic]
    pub agent: Address,
}

#[contractevent]
pub struct UnspentWithdrawn {
    #[topic]
    pub agent: Address,
    pub amount: i128,
    pub funded: i128,
}

#[contract]
pub struct AgentBudgetGuard;

fn owner(env: &Env) -> Address {
    env.storage().instance().get(&DataKey::Owner).unwrap()
}

fn token_id(env: &Env) -> Address {
    env.storage().instance().get(&DataKey::Token).unwrap()
}

fn extend_instance(env: &Env) {
    env.storage()
        .instance()
        .extend_ttl(TTL_THRESHOLD, TTL_EXTEND);
}

fn load_policy(env: &Env, agent: &Address) -> Result<AgentPolicy, Error> {
    let key = DataKey::Agent(agent.clone());
    let policy: AgentPolicy = env
        .storage()
        .persistent()
        .get(&key)
        .ok_or(Error::AgentNotFound)?;
    env.storage()
        .persistent()
        .extend_ttl(&key, TTL_THRESHOLD, TTL_EXTEND);
    Ok(policy)
}

fn store_policy(env: &Env, agent: &Address, policy: &AgentPolicy) {
    let key = DataKey::Agent(agent.clone());
    env.storage().persistent().set(&key, policy);
    env.storage()
        .persistent()
        .extend_ttl(&key, TTL_THRESHOLD, TTL_EXTEND);
}

fn require_owner(env: &Env) -> Address {
    let owner = owner(env);
    owner.require_auth();
    owner
}

#[contractimpl]
impl AgentBudgetGuard {
    pub fn __constructor(env: Env, owner: Address, token: Address) {
        let s = env.storage().instance();
        s.set(&DataKey::Owner, &owner);
        s.set(&DataKey::Token, &token);
        s.set(&DataKey::AttemptCount, &0u64);
        extend_instance(&env);
    }

    /// Create a spending policy for an agent. Owner only.
    pub fn create_agent(
        env: Env,
        agent: Address,
        budget_total: i128,
        per_tx_limit: i128,
        allowlist: Vec<Address>,
        expires_at: u64,
    ) -> Result<(), Error> {
        require_owner(&env);
        if env
            .storage()
            .persistent()
            .has(&DataKey::Agent(agent.clone()))
        {
            return Err(Error::AgentAlreadyExists);
        }
        if budget_total <= 0 || per_tx_limit <= 0 || per_tx_limit > budget_total {
            return Err(Error::InvalidAmount);
        }
        if allowlist.is_empty() || allowlist.len() > MAX_ALLOWLIST {
            return Err(Error::AllowlistTooLarge);
        }
        if expires_at <= env.ledger().timestamp() {
            return Err(Error::PolicyExpired);
        }
        let policy = AgentPolicy {
            budget_total,
            funded: 0,
            spent: 0,
            per_tx_limit,
            allowlist,
            expires_at,
            revoked: false,
        };
        store_policy(&env, &agent, &policy);
        extend_instance(&env);
        AgentCreated {
            agent,
            budget_total,
            per_tx_limit,
            expires_at,
        }
        .publish(&env);
        Ok(())
    }

    /// Fund an agent's escrow: pulls token owner -> contract inside the
    /// owner's own authorization. Rejects over-funding past budget_total.
    /// Returns the new funded amount.
    pub fn fund_agent(env: Env, agent: Address, amount: i128) -> Result<i128, Error> {
        let owner = require_owner(&env);
        let mut policy = load_policy(&env, &agent)?;
        if amount <= 0 {
            return Err(Error::InvalidAmount);
        }
        let new_funded = policy
            .funded
            .checked_add(amount)
            .ok_or(Error::BudgetExceeded)?;
        if new_funded > policy.budget_total {
            return Err(Error::BudgetExceeded);
        }
        token::TokenClient::new(&env, &token_id(&env)).transfer(
            &owner,
            &env.current_contract_address(),
            &amount,
        );
        policy.funded = new_funded;
        store_policy(&env, &agent, &policy);
        extend_instance(&env);
        AgentFunded {
            agent,
            amount,
            funded: new_funded,
        }
        .publish(&env);
        Ok(new_funded)
    }

    /// Agent-signed payment attempt. Unregistered agent errors with no
    /// receipt (anti-spam); policy violations return a stored Rejected
    /// receipt and move no funds.
    pub fn attempt_pay(
        env: Env,
        agent: Address,
        recipient: Address,
        amount: i128,
        memo: Option<String>,
    ) -> Result<Receipt, Error> {
        let _ = memo; // accepted for off-chain correlation; not stored
        let mut policy = load_policy(&env, &agent)?;
        agent.require_auth();

        let now = env.ledger().timestamp();
        let spent_plus = policy.spent.checked_add(amount);
        let reason: u32 = if policy.revoked {
            Error::AgentRevoked as u32
        } else if now >= policy.expires_at {
            Error::PolicyExpired as u32
        } else if amount <= 0 {
            Error::InvalidAmount as u32
        } else if !policy.allowlist.contains(&recipient) {
            Error::RecipientNotAllowed as u32
        } else if amount > policy.per_tx_limit {
            Error::PerTxLimitExceeded as u32
        } else if spent_plus.is_none() || spent_plus.unwrap() > policy.budget_total {
            Error::BudgetExceeded as u32
        } else if spent_plus.unwrap() > policy.funded {
            Error::InsufficientFunded as u32
        } else {
            0
        };

        let receipt_id: u64 = env
            .storage()
            .instance()
            .get(&DataKey::AttemptCount)
            .unwrap_or(0)
            + 1;
        env.storage()
            .instance()
            .set(&DataKey::AttemptCount, &receipt_id);

        let status = if reason == 0 {
            // Effects before interaction: spent is updated before transfer.
            policy.spent = spent_plus.unwrap();
            store_policy(&env, &agent, &policy);
            token::TokenClient::new(&env, &token_id(&env)).transfer(
                &env.current_contract_address(),
                &recipient,
                &amount,
            );
            PaymentStatus::Executed
        } else {
            PaymentStatus::Rejected
        };

        let ceiling = core::cmp::min(policy.budget_total, policy.funded);
        let budget_remaining = ceiling - policy.spent;
        let receipt = Receipt {
            receipt_id,
            status,
            reason_code: reason,
            agent: agent.clone(),
            recipient: recipient.clone(),
            amount,
            budget_remaining,
            ledger_timestamp: now,
        };
        let key = DataKey::Receipt(receipt_id);
        env.storage().persistent().set(&key, &receipt);
        env.storage()
            .persistent()
            .extend_ttl(&key, TTL_THRESHOLD, TTL_EXTEND);
        extend_instance(&env);

        match status {
            PaymentStatus::Executed => PaymentExecuted {
                agent,
                recipient,
                receipt_id,
                amount,
                budget_remaining,
            }
            .publish(&env),
            PaymentStatus::Rejected => PaymentRejected {
                agent,
                recipient,
                receipt_id,
                amount,
                reason_code: reason,
                budget_remaining,
            }
            .publish(&env),
        }
        Ok(receipt)
    }

    /// Kill-switch. Owner only, idempotent.
    pub fn revoke_agent(env: Env, agent: Address) -> Result<(), Error> {
        require_owner(&env);
        let mut policy = load_policy(&env, &agent)?;
        if !policy.revoked {
            policy.revoked = true;
            store_policy(&env, &agent, &policy);
            AgentRevoked { agent }.publish(&env);
        }
        extend_instance(&env);
        Ok(())
    }

    /// Withdraw unspent escrow back to the owner. Works after revoke/expiry.
    /// Returns the new funded amount.
    pub fn withdraw_unspent(env: Env, agent: Address, amount: i128) -> Result<i128, Error> {
        let owner = require_owner(&env);
        let mut policy = load_policy(&env, &agent)?;
        if amount <= 0 {
            return Err(Error::InvalidAmount);
        }
        if amount > policy.funded - policy.spent {
            return Err(Error::WithdrawExceedsUnspent);
        }
        policy.funded -= amount;
        store_policy(&env, &agent, &policy);
        token::TokenClient::new(&env, &token_id(&env)).transfer(
            &env.current_contract_address(),
            &owner,
            &amount,
        );
        extend_instance(&env);
        UnspentWithdrawn {
            agent,
            amount,
            funded: policy.funded,
        }
        .publish(&env);
        Ok(policy.funded)
    }

    pub fn get_agent(env: Env, agent: Address) -> Result<AgentPolicy, Error> {
        load_policy(&env, &agent)
    }

    pub fn get_receipt(env: Env, receipt_id: u64) -> Option<Receipt> {
        let key = DataKey::Receipt(receipt_id);
        let receipt: Option<Receipt> = env.storage().persistent().get(&key);
        if receipt.is_some() {
            env.storage()
                .persistent()
                .extend_ttl(&key, TTL_THRESHOLD, TTL_EXTEND);
        }
        receipt
    }

    pub fn attempt_count(env: Env) -> u64 {
        env.storage()
            .instance()
            .get(&DataKey::AttemptCount)
            .unwrap_or(0)
    }

    pub fn get_owner(env: Env) -> Address {
        owner(&env)
    }

    pub fn get_token(env: Env) -> Address {
        token_id(&env)
    }
}

#[cfg(test)]
mod test;
