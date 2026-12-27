use super::*;
use soroban_sdk::{
    testutils::{Address as _, Ledger, MockAuth, MockAuthInvoke},
    token, vec, IntoVal,
};

const XLM: i128 = 10_000_000;

struct Fixture {
    env: Env,
    contract_id: Address,
    owner: Address,
    agent: Address,
    merchant: Address,
    stranger: Address,
    token_id: Address,
}

fn setup() -> Fixture {
    let env = Env::default();
    env.mock_all_auths();
    env.ledger().set_timestamp(1_700_000_000);
    let owner = Address::generate(&env);
    let agent = Address::generate(&env);
    let merchant = Address::generate(&env);
    let stranger = Address::generate(&env);
    let sac = env.register_stellar_asset_contract_v2(owner.clone());
    let token_id = sac.address();
    token::StellarAssetClient::new(&env, &token_id).mint(&owner, &(1_000 * XLM));
    let contract_id = env.register(AgentBudgetGuard, (owner.clone(), token_id.clone()));
    Fixture {
        env,
        contract_id,
        owner,
        agent,
        merchant,
        stranger,
        token_id,
    }
}

fn client(f: &Fixture) -> AgentBudgetGuardClient<'_> {
    AgentBudgetGuardClient::new(&f.env, &f.contract_id)
}

fn create_and_fund(f: &Fixture, budget: i128, per_tx: i128, fund: i128) {
    let c = client(f);
    c.create_agent(
        &f.agent,
        &budget,
        &per_tx,
        &vec![&f.env, f.merchant.clone()],
        &(f.env.ledger().timestamp() + 3600),
    );
    if fund > 0 {
        c.fund_agent(&f.agent, &fund);
    }
}

fn merchant_balance(f: &Fixture) -> i128 {
    token::TokenClient::new(&f.env, &f.token_id).balance(&f.merchant)
}

#[test]
fn executed_attempt_moves_funds_and_stores_receipt() {
    let f = setup();
    create_and_fund(&f, 50 * XLM, 5 * XLM, 50 * XLM);
    let c = client(&f);
    let receipt = c.attempt_pay(&f.agent, &f.merchant, &(3 * XLM), &None);
    assert_eq!(receipt.receipt_id, 1);
    assert_eq!(receipt.status, PaymentStatus::Executed);
    assert_eq!(receipt.reason_code, 0);
    assert_eq!(receipt.budget_remaining, 47 * XLM);
    assert_eq!(merchant_balance(&f), 3 * XLM);
    assert_eq!(c.get_agent(&f.agent).spent, 3 * XLM);
    assert_eq!(c.get_receipt(&1), Some(receipt));
    assert_eq!(c.get_receipt(&2), None);
    assert_eq!(c.attempt_count(), 1);
}

#[test]
fn demo_story_rejections_7_6_3_and_withdraw_47() {
    let f = setup();
    create_and_fund(&f, 50 * XLM, 5 * XLM, 50 * XLM);
    let c = client(&f);
    assert_eq!(
        c.attempt_pay(&f.agent, &f.merchant, &(3 * XLM), &None)
            .reason_code,
        0
    );
    let r = c.attempt_pay(&f.agent, &f.merchant, &(6 * XLM), &None);
    assert_eq!((r.status, r.reason_code), (PaymentStatus::Rejected, 7));
    let r = c.attempt_pay(&f.agent, &f.stranger, &XLM, &None);
    assert_eq!((r.status, r.reason_code), (PaymentStatus::Rejected, 6));
    c.revoke_agent(&f.agent);
    c.revoke_agent(&f.agent); // idempotent
    let r = c.attempt_pay(&f.agent, &f.merchant, &XLM, &None);
    assert_eq!((r.status, r.reason_code), (PaymentStatus::Rejected, 3));
    assert_eq!(c.attempt_count(), 4);
    assert_eq!(merchant_balance(&f), 3 * XLM);
    let funded = c.withdraw_unspent(&f.agent, &(47 * XLM));
    assert_eq!(funded, 3 * XLM);
    let policy = c.get_agent(&f.agent);
    assert_eq!(policy.funded - policy.spent, 0);
    for (id, expected) in [(1u64, 0u32), (2, 7), (3, 6), (4, 3)] {
        assert_eq!(c.get_receipt(&id).unwrap().reason_code, expected);
    }
}

#[test]
fn rejection_reasons_4_5_8_9() {
    // #5 invalid amount and #9 insufficient funded, #8 budget.
    let f = setup();
    create_and_fund(&f, 10 * XLM, 10 * XLM, 4 * XLM);
    let c = client(&f);
    assert_eq!(
        c.attempt_pay(&f.agent, &f.merchant, &0, &None).reason_code,
        5
    );
    assert_eq!(
        c.attempt_pay(&f.agent, &f.merchant, &(5 * XLM), &None)
            .reason_code,
        9
    );
    c.fund_agent(&f.agent, &(6 * XLM));
    assert_eq!(
        c.attempt_pay(&f.agent, &f.merchant, &(10 * XLM), &None)
            .reason_code,
        0
    );
    assert_eq!(
        c.attempt_pay(&f.agent, &f.merchant, &XLM, &None)
            .reason_code,
        8
    );
    // Overflow spent + amount -> reason 8, not a trap.
    assert_eq!(
        c.attempt_pay(&f.agent, &f.merchant, &i128::MAX, &None)
            .reason_code,
        7 // per-tx cap is checked before budget; still a receipt, no trap
    );

    // #4 expired.
    let f = setup();
    create_and_fund(&f, 10 * XLM, 5 * XLM, 10 * XLM);
    f.env
        .ledger()
        .set_timestamp(f.env.ledger().timestamp() + 3601);
    let c = client(&f);
    assert_eq!(
        c.attempt_pay(&f.agent, &f.merchant, &XLM, &None)
            .reason_code,
        4
    );
    // Withdraw still works after expiry.
    assert_eq!(c.withdraw_unspent(&f.agent, &(10 * XLM)), 0);
}

#[test]
fn check_order_revoked_beats_stranger() {
    let f = setup();
    create_and_fund(&f, 50 * XLM, 5 * XLM, 50 * XLM);
    let c = client(&f);
    c.revoke_agent(&f.agent);
    assert_eq!(
        c.attempt_pay(&f.agent, &f.stranger, &(6 * XLM), &None)
            .reason_code,
        3
    );
}

#[test]
fn unregistered_agent_errors_without_receipt() {
    let f = setup();
    create_and_fund(&f, 50 * XLM, 5 * XLM, 50 * XLM);
    let c = client(&f);
    let ghost = Address::generate(&f.env);
    let result = c.try_attempt_pay(&ghost, &f.merchant, &XLM, &None);
    assert_eq!(result, Err(Ok(Error::AgentNotFound)));
    assert_eq!(c.attempt_count(), 0);
    assert_eq!(c.get_receipt(&1), None);
}

#[test]
fn owner_cannot_pay_on_agents_behalf() {
    let f = setup();
    create_and_fund(&f, 50 * XLM, 5 * XLM, 50 * XLM);
    // Only the owner's authorization is mocked; agent.require_auth must fail.
    f.env.mock_auths(&[MockAuth {
        address: &f.owner,
        invoke: &MockAuthInvoke {
            contract: &f.contract_id,
            fn_name: "attempt_pay",
            args: (f.agent.clone(), f.merchant.clone(), XLM, None::<String>).into_val(&f.env),
            sub_invokes: &[],
        },
    }]);
    let c = client(&f);
    let result = c.try_attempt_pay(&f.agent, &f.merchant, &XLM, &None);
    assert!(result.is_err());
    f.env.mock_all_auths();
    assert_eq!(c.attempt_count(), 0);
    assert_eq!(merchant_balance(&f), 0);
}

#[test]
fn create_and_fund_validation() {
    let f = setup();
    let c = client(&f);
    let expiry = f.env.ledger().timestamp() + 3600;
    // Allowlist empty / too large.
    assert_eq!(
        c.try_create_agent(&f.agent, &(50 * XLM), &(5 * XLM), &vec![&f.env], &expiry),
        Err(Ok(Error::AllowlistTooLarge))
    );
    let mut big: Vec<Address> = vec![&f.env];
    for _ in 0..17 {
        big.push_back(Address::generate(&f.env));
    }
    assert_eq!(
        c.try_create_agent(&f.agent, &(50 * XLM), &(5 * XLM), &big, &expiry),
        Err(Ok(Error::AllowlistTooLarge))
    );
    // Invalid amounts.
    assert_eq!(
        c.try_create_agent(
            &f.agent,
            &0,
            &(5 * XLM),
            &vec![&f.env, f.merchant.clone()],
            &expiry
        ),
        Err(Ok(Error::InvalidAmount))
    );
    create_and_fund(&f, 50 * XLM, 5 * XLM, 0);
    // Duplicate agent.
    assert_eq!(
        c.try_create_agent(
            &f.agent,
            &(50 * XLM),
            &(5 * XLM),
            &vec![&f.env, f.merchant.clone()],
            &expiry
        ),
        Err(Ok(Error::AgentAlreadyExists))
    );
    // Over-funding rejected, funded unchanged.
    assert_eq!(
        c.try_fund_agent(&f.agent, &(51 * XLM)),
        Err(Ok(Error::BudgetExceeded))
    );
    assert_eq!(c.get_agent(&f.agent).funded, 0);
    // Unknown agent getters/funders.
    let ghost = Address::generate(&f.env);
    assert_eq!(c.try_get_agent(&ghost), Err(Ok(Error::AgentNotFound)));
    assert_eq!(
        c.try_fund_agent(&ghost, &XLM),
        Err(Ok(Error::AgentNotFound))
    );
}

#[test]
fn withdraw_validation_and_invariant() {
    let f = setup();
    create_and_fund(&f, 50 * XLM, 5 * XLM, 50 * XLM);
    let c = client(&f);
    c.attempt_pay(&f.agent, &f.merchant, &(3 * XLM), &None);
    c.attempt_pay(&f.agent, &f.merchant, &(6 * XLM), &None);
    assert_eq!(
        c.try_withdraw_unspent(&f.agent, &(48 * XLM)),
        Err(Ok(Error::WithdrawExceedsUnspent))
    );
    let policy = c.get_agent(&f.agent);
    assert!(policy.spent <= policy.funded && policy.funded <= policy.budget_total);
    assert_eq!(c.withdraw_unspent(&f.agent, &(47 * XLM)), 3 * XLM);
}

#[test]
fn second_agent_does_not_disturb_first() {
    let f = setup();
    create_and_fund(&f, 50 * XLM, 5 * XLM, 50 * XLM);
    let c = client(&f);
    let agent2 = Address::generate(&f.env);
    c.create_agent(
        &agent2,
        &(10 * XLM),
        &(2 * XLM),
        &vec![&f.env, f.stranger.clone()],
        &(f.env.ledger().timestamp() + 3600),
    );
    c.fund_agent(&agent2, &(10 * XLM));
    c.attempt_pay(&agent2, &f.stranger, &(2 * XLM), &None);
    let p1 = c.get_agent(&f.agent);
    assert_eq!((p1.funded, p1.spent), (50 * XLM, 0));
    assert_eq!(c.get_owner(), f.owner);
    assert_eq!(c.get_token(), f.token_id);
}
