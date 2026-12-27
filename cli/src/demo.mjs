#!/usr/bin/env node
/**
 * Agent Budget Guard — one-command testnet demo.
 *
 * Full demo (default):
 *   Friendbot actors -> deploy (WASM_PATH) or reuse CONTRACT_ID ->
 *   create_agent (budget 50, per-tx 5 XLM) -> fund_agent 50 ->
 *   attempt 3 XLM executed -> attempt 6 rejected #7 ->
 *   attempt 1 to stranger rejected #6 -> revoke ->
 *   attempt 1 rejected #3 -> withdraw_unspent 47 ->
 *   read back 4 receipts via get_receipt -> Evidence block.
 *   Exit 0 only if every assert matches.
 *
 * Spike read-back (--spike):
 *   Reads get_receipt(1|2|3) + attempt_count from the already-verified
 *   spike vault, proving the CLI read path live on testnet without the
 *   full contract.
 *
 * Testnet only. Throwaway keypairs are generated in memory; secrets are
 * never printed or written to disk. The owner secret is passed to the
 * stellar CLI deploy step via the STELLAR_ACCOUNT env var only.
 *
 * Egress note: some environments reach testnet RPC only through a proxy
 * the stellar CLI / Node fetch do not use. Point STELLAR_RPC_URL at a
 * a local RPC forwarder in that case (default is the public testnet RPC);
 * Friendbot/Horizon fetches honor https_proxy via undici ProxyAgent.
 */
import { execFile } from "node:child_process";
import { writeFile } from "node:fs/promises";
import { promisify } from "node:util";
import { Keypair, Networks, TransactionBuilder, contract } from "@stellar/stellar-sdk";

const execFileAsync = promisify(execFile);

const RPC_URL = process.env.STELLAR_RPC_URL ?? "https://soroban-testnet.stellar.org";
const PASSPHRASE = process.env.STELLAR_NETWORK_PASSPHRASE ?? Networks.TESTNET;
const HORIZON = process.env.HORIZON_URL ?? "https://horizon-testnet.stellar.org";
const FRIENDBOT = process.env.FRIENDBOT_URL ?? "https://friendbot.stellar.org";
const STELLAR_BIN = process.env.STELLAR_BIN ?? "stellar";
// Native XLM SAC on testnet, derived via `stellar contract id asset
// --asset native`. Used only as fallback when the CLI is unavailable;
// TOKEN_SAC_ID env or live derivation take precedence.
const TESTNET_NATIVE_SAC = "CDLZFC3SYJYDZT7K67VZ75HPJVIEUVNIXF47ZG2FB2RMQQVU2HHGCYSC";
const SPIKE_VAULT = "CC2AE3DH7UPBDYKFGMQV67I5Y6TOECVU6IUS4HLTIKFPXHWHQRL5WA7B";
const SPIKE_PUBLIC_KEY =
  process.env.SPIKE_PUBLIC_KEY ?? "GAVU6V5TCGMJ3AVUUZX2HNDB2CBMZZRE6A6FYJW6CKMPCOAKWQTKG3KI";

const XLM = 10_000_000n;
const xlm = (n) => BigInt(n) * XLM;

let failures = 0;
function assertEq(actual, expected, label) {
  const a = typeof actual === "bigint" ? actual.toString() : JSON.stringify(actual);
  const e = typeof expected === "bigint" ? expected.toString() : JSON.stringify(expected);
  if (a === e) {
    console.log(`  ok   ${label} = ${a}`);
  } else {
    failures += 1;
    console.error(`  FAIL ${label}: expected ${e}, got ${a}`);
  }
}
function assertTrue(cond, label) {
  assertEq(Boolean(cond), true, label);
}

/** Route Node fetch through the egress proxy when one is configured. */
async function setupProxyFetch() {
  const proxy = process.env.https_proxy ?? process.env.HTTPS_PROXY;
  if (!proxy) return;
  try {
    // EnvHttpProxyAgent honors NO_PROXY, so the localhost RPC forwarder
    // stays direct while Friendbot/Horizon go through the egress proxy.
    const { EnvHttpProxyAgent, setGlobalDispatcher } = await import("undici");
    setGlobalDispatcher(new EnvHttpProxyAgent());
  } catch {
    console.warn("warn: undici unavailable, Friendbot/Horizon fetch will go direct");
  }
}

async function friendbotFund(publicKey, label) {
  for (let attempt = 1; attempt <= 5; attempt += 1) {
    const res = await fetch(`${FRIENDBOT}?addr=${encodeURIComponent(publicKey)}`);
    if (res.ok) {
      const body = await res.json().catch(() => ({}));
      console.log(`funded ${label} ${publicKey} via Friendbot tx ${body.hash ?? "?"}`);
      return body.hash;
    }
    const text = await res.text().catch(() => "");
    // Friendbot returns 400 when the account already exists/funded.
    if (res.status === 400 && /already|exist/i.test(text)) {
      console.log(`${label} ${publicKey} already funded`);
      return undefined;
    }
    console.warn(`friendbot ${label} attempt ${attempt}: HTTP ${res.status} ${text.slice(0, 160)}`);
    await new Promise((r) => setTimeout(r, 3000));
  }
  throw new Error(`Friendbot could not fund ${label} ${publicKey}`);
}

async function nativeBalance(publicKey) {
  const res = await fetch(`${HORIZON}/accounts/${publicKey}`);
  if (!res.ok) throw new Error(`Horizon account ${publicKey}: HTTP ${res.status}`);
  const body = await res.json();
  const native = body.balances.find((b) => b.asset_type === "native");
  // Exact stroops from decimal string, no float math.
  const [whole, frac = ""] = native.balance.split(".");
  return BigInt(whole) * XLM + BigInt((frac + "0000000").slice(0, 7));
}

/** contract.Client bound to one actor keypair (source account + signer). */
async function clientFor(contractId, keypair) {
  return contract.Client.from({
    contractId,
    networkPassphrase: PASSPHRASE,
    rpcUrl: RPC_URL,
    // Local RPC forwarder is plain HTTP on localhost.
    allowHttp: RPC_URL.startsWith("http://"),
    publicKey: keypair.publicKey(),
    signTransaction: async (xdr, opts) => {
      const tx = TransactionBuilder.fromXDR(xdr, opts?.networkPassphrase ?? PASSPHRASE);
      tx.sign(keypair);
      return { signedTxXdr: tx.toXDR(), signerAddress: keypair.publicKey() };
    },
  });
}

function txHashOf(sent) {
  return (
    sent?.getTransactionResponse?.txHash ??
    sent?.sendTransactionResponse?.hash ??
    sent?.hash ??
    undefined
  );
}

/** Simulate + sign + send a write call; returns {result, txHash}. */
async function send(client, method, args) {
  const assembled = await client[method](args);
  const sent = await assembled.signAndSend();
  const result =
    sent.result && typeof sent.result === "object" && "value" in sent.result
      ? sent.result.value
      : sent.result;
  return { result, txHash: txHashOf(sent) };
}

/** Read-only simulation call; returns the decoded result. */
async function read(client, method, args) {
  const assembled = await client[method](args);
  return assembled.result;
}

/** get_receipt arg name differs spike (id) vs spec (receipt_id); try both. */
async function getReceipt(client, id) {
  try {
    return await read(client, "get_receipt", { id: BigInt(id) });
  } catch {
    return read(client, "get_receipt", { receipt_id: BigInt(id) });
  }
}

/** Normalize spike (status 1/2, reason) and full (enum status, reason_code). */
function normalizeReceipt(r) {
  if (r == null) return null;
  // Result<Receipt, Error> decodes as { value: receipt } on write,
  // { tag: "Ok", values: [receipt] } in some SDK paths.
  if (r.value && typeof r.value === "object") r = r.value;
  if (r.tag === "Ok" && Array.isArray(r.values)) r = r.values[0];
  if (r == null) return null;
  let status = r.status;
  if (typeof status === "object") status = status.tag ?? Object.keys(status)[0];
  if (status === 1 || status === "1") status = "Executed";
  if (status === 2 || status === "2") status = "Rejected";
  return {
    id: r.id ?? r.receipt_id,
    status,
    reason: Number(r.reason ?? r.reason_code ?? 0),
    agent: r.agent,
    recipient: r.recipient,
    amount: BigInt(r.amount),
    budgetRemaining:
      r.budget_remaining != null ? BigInt(r.budget_remaining) : undefined,
    spentAfter: r.spent_after != null ? BigInt(r.spent_after) : undefined,
  };
}

async function deriveSacId() {
  if (process.env.TOKEN_SAC_ID) return process.env.TOKEN_SAC_ID;
  try {
    const { stdout } = await execFileAsync(STELLAR_BIN, [
      "contract", "id", "asset", "--asset", "native",
      "--rpc-url", RPC_URL, "--network-passphrase", PASSPHRASE,
    ]);
    const id = stdout.trim().split(/\s+/).pop();
    if (/^C[A-Z2-7]{55}$/.test(id)) return id;
    throw new Error(`unexpected CLI output: ${stdout.slice(0, 120)}`);
  } catch (err) {
    console.warn(`warn: SAC derivation via CLI failed (${err.message}); using known testnet native SAC`);
    return TESTNET_NATIVE_SAC;
  }
}

async function deployContract(ownerKeypair, tokenSacId) {
  const wasm = process.env.WASM_PATH;
  if (!wasm) {
    throw new Error(
      "Set CONTRACT_ID to an already-deployed Agent Budget Guard, or WASM_PATH " +
        "to the built contract WASM so the demo can deploy it via the stellar CLI.",
    );
  }
  const { stdout, stderr } = await execFileAsync(
    STELLAR_BIN,
    [
      "contract", "deploy", "--wasm", wasm,
      "--rpc-url", RPC_URL, "--network-passphrase", PASSPHRASE,
      "--", "--owner", ownerKeypair.publicKey(), "--token", tokenSacId,
    ],
    { env: { ...process.env, STELLAR_ACCOUNT: ownerKeypair.secret() } },
  );
  const contractId = stdout.match(/C[A-Z2-7]{55}/)?.[0];
  if (!contractId) throw new Error(`deploy produced no contract ID: ${stdout} ${stderr}`);
  // stderr mentions the WASM hash first; the deploy tx hash comes last.
  const txHash = stderr.match(/\b[0-9a-f]{64}\b/g)?.at(-1);
  return { contractId, txHash };
}

async function spikeReadback() {
  await setupProxyFetch();
  console.log(`spike read-back against vault ${SPIKE_VAULT} via ${RPC_URL}`);
  const reader = Keypair.fromPublicKey(SPIKE_PUBLIC_KEY);
  const client = await clientFor(SPIKE_VAULT, reader);

  const r1 = normalizeReceipt(await getReceipt(client, 1));
  const r2 = normalizeReceipt(await getReceipt(client, 2));
  const r3 = await getReceipt(client, 3);
  const count = await read(client, "attempt_count", {});

  console.log("get_receipt(1) =", JSON.stringify(r1, (_, v) => (typeof v === "bigint" ? v.toString() : v)));
  console.log("get_receipt(2) =", JSON.stringify(r2, (_, v) => (typeof v === "bigint" ? v.toString() : v)));
  console.log("get_receipt(3) =", r3 ?? null);
  console.log("attempt_count() =", count?.toString());

  assertEq(r1?.status, "Executed", "receipt 1 status");
  assertEq(r1?.reason, 0, "receipt 1 reason");
  assertEq(r1?.amount, xlm(1), "receipt 1 amount stroops");
  assertEq(r2?.status, "Rejected", "receipt 2 status");
  assertEq(r2?.reason, 7, "receipt 2 reason PerTxLimitExceeded");
  assertEq(r2?.amount, xlm(3), "receipt 2 amount stroops");
  // Receipt 3+ may exist from the spike-write proof; count only grows.
  assertTrue(BigInt(count) >= 2n, "attempt_count >= 2");
  if (r3 != null) assertEq(normalizeReceipt(r3)?.reason, 7, "receipt 3 reason (spike-write)");
  return failures;
}

async function fullDemo() {
  if (!process.env.CONTRACT_ID && !process.env.WASM_PATH) {
    throw new Error(
      "Set CONTRACT_ID to an already-deployed Agent Budget Guard, or WASM_PATH " +
        "to the built contract WASM so the demo can deploy it via the stellar CLI. ",
    );
  }
  await setupProxyFetch();
  const owner = Keypair.random();
  const agent = Keypair.random();
  const merchant = Keypair.random();
  const stranger = Keypair.random();
  const actors = { owner, agent, merchant, stranger };
  for (const [label, kp] of Object.entries(actors)) {
    await friendbotFund(kp.publicKey(), label);
  }

  const tokenSacId = await deriveSacId();
  console.log(`native XLM SAC: ${tokenSacId}`);

  const steps = [];
  let contractId = process.env.CONTRACT_ID;
  if (contractId) {
    console.log(`reusing CONTRACT_ID ${contractId}`);
    steps.push({ step: "deploy (reused)", result: contractId, txHash: null });
  } else {
    const deployed = await deployContract(owner, tokenSacId);
    contractId = deployed.contractId;
    console.log(`deployed ${contractId} tx ${deployed.txHash ?? "?"}`);
    steps.push({ step: "deploy", result: contractId, txHash: deployed.txHash ?? null });
  }

  const ownerClient = await clientFor(contractId, owner);
  const agentClient = await clientFor(contractId, agent);
  const merchantBefore = await nativeBalance(merchant.publicKey());
  const strangerBefore = await nativeBalance(stranger.publicKey());

  const expiresAt = BigInt(Math.floor(Date.now() / 1000) + 3600);
  let r = await send(ownerClient, "create_agent", {
    agent: agent.publicKey(),
    budget_total: xlm(50),
    per_tx_limit: xlm(5),
    allowlist: [merchant.publicKey()],
    expires_at: expiresAt,
  });
  steps.push({ step: "create_agent budget=50 per-tx=5", result: "policy stored", txHash: r.txHash });
  console.log(`create_agent tx ${r.txHash}`);

  r = await send(ownerClient, "fund_agent", { agent: agent.publicKey(), amount: xlm(50) });
  steps.push({ step: "fund_agent 50 XLM", result: `funded=${r.result}`, txHash: r.txHash });
  console.log(`fund_agent tx ${r.txHash}`);

  async function attempt(recipient, amountXlm, label) {
    // memo is Option<BytesN<32>> in the locked spec; bindings differ on
    // how an absent option is passed, so try the shapes at simulation
    // time only (nothing is sent until signAndSend).
    const base = { agent: agent.publicKey(), recipient: recipient.publicKey(), amount: xlm(amountXlm) };
    let assembled;
    let lastErr;
    for (const args of [{ ...base, memo: undefined }, base, { ...base, memo: null }]) {
      try {
        assembled = await agentClient.attempt_pay(args);
        break;
      } catch (err) {
        lastErr = err;
      }
    }
    if (!assembled) throw lastErr;
    const sent = await assembled.signAndSend();
    if (process.env.DEBUG) {
      console.log("raw attempt result:", JSON.stringify(sent.result, (_, v) => (typeof v === "bigint" ? `${v}n` : v)));
    }
    const receipt = normalizeReceipt(sent.result);
    const txHash = txHashOf(sent);
    console.log(
      `${label}: ${receipt.status} reason=${receipt.reason} receipt=${receipt.id} tx ${txHash}`,
    );
    steps.push({
      step: label,
      result: `${receipt.status} reason=${receipt.reason} receipt=${receipt.id}`,
      txHash,
    });
    return receipt;
  }

  const executed = await attempt(merchant, 3, "attempt_pay 3 XLM allowlisted");
  assertEq(executed.status, "Executed", "attempt 3 XLM status");
  assertEq(executed.reason, 0, "attempt 3 XLM reason");

  const overCap = await attempt(merchant, 6, "attempt_pay 6 XLM over per-tx cap");
  assertEq(overCap.status, "Rejected", "attempt 6 XLM status");
  assertEq(overCap.reason, 7, "attempt 6 XLM reason PerTxLimitExceeded");

  const notAllowed = await attempt(stranger, 1, "attempt_pay 1 XLM non-allowlisted");
  assertEq(notAllowed.status, "Rejected", "attempt stranger status");
  assertEq(notAllowed.reason, 6, "attempt stranger reason RecipientNotAllowed");

  r = await send(ownerClient, "revoke_agent", { agent: agent.publicKey() });
  steps.push({ step: "revoke_agent", result: "kill-switch on", txHash: r.txHash });
  console.log(`revoke_agent tx ${r.txHash}`);

  const afterRevoke = await attempt(merchant, 1, "attempt_pay 1 XLM after revoke");
  assertEq(afterRevoke.status, "Rejected", "attempt after revoke status");
  assertEq(afterRevoke.reason, 3, "attempt after revoke reason AgentRevoked");

  r = await send(ownerClient, "withdraw_unspent", { agent: agent.publicKey(), amount: xlm(47) });
  steps.push({ step: "withdraw_unspent 47 XLM", result: `funded=${r.result}`, txHash: r.txHash });
  console.log(`withdraw_unspent tx ${r.txHash}`);

  // Read back all four stored receipts; they must match the attempts.
  const receipts = [];
  for (let id = 1; id <= 4; id += 1) {
    const receipt = normalizeReceipt(await getReceipt(ownerClient, id));
    receipts.push(receipt);
    console.log(`get_receipt(${id}) = ${receipt.status} reason=${receipt.reason} amount=${receipt.amount}`);
  }
  assertEq(receipts.map((x) => x.status).join(","), "Executed,Rejected,Rejected,Rejected", "receipt statuses");
  assertEq(receipts.map((x) => x.reason).join(","), "0,7,6,3", "receipt reasons");
  const count = await read(ownerClient, "attempt_count", {});
  assertEq(BigInt(count), 4n, "attempt_count");

  const policy = await read(ownerClient, "get_agent", { agent: agent.publicKey() });
  if (policy && policy.spent != null) assertEq(BigInt(policy.spent), xlm(3), "policy spent");
  if (policy && policy.funded != null) {
    assertEq(BigInt(policy.funded) - BigInt(policy.spent ?? 0), 0n, "escrow empty after withdraw");
  }

  const merchantAfter = await nativeBalance(merchant.publicKey());
  const strangerAfter = await nativeBalance(stranger.publicKey());
  assertEq(merchantAfter - merchantBefore, xlm(3), "merchant balance delta stroops");
  assertEq(strangerAfter - strangerBefore, 0n, "stranger balance delta stroops");

  const evidence = {
    network: "testnet",
    contractId,
    tokenSacId,
    actors: Object.fromEntries(Object.entries(actors).map(([k, kp]) => [k, kp.publicKey()])),
    steps,
    receipts: receipts.map((x) => ({
      ...x,
      id: x.id?.toString(),
      amount: x.amount.toString(),
      budgetRemaining: x.budgetRemaining?.toString(),
      spentAfter: x.spentAfter?.toString(),
    })),
    finalState: { spentXlm: "3", attemptCount: 4, escrowEmpty: true },
    generatedAt: new Date().toISOString(),
  };

  console.log("\n## Evidence\n");
  console.log(`Contract: https://stellar.expert/explorer/testnet/contract/${contractId}`);
  console.log("| Step | Result | Transaction |");
  console.log("|---|---|---|");
  for (const s of steps) {
    const link = s.txHash
      ? `[\`${s.txHash}\`](https://stellar.expert/explorer/testnet/tx/${s.txHash})`
      : "—";
    console.log(`| ${s.step} | ${s.result} | ${link} |`);
  }
  console.log("\n```json");
  console.log(JSON.stringify(evidence, null, 2));
  console.log("```");

  if (process.env.WRITE_EVIDENCE !== "0" && failures === 0) {
    const path = new URL("../../deployments/testnet.json", import.meta.url);
    await writeFile(path, `${JSON.stringify(evidence, null, 2)}\n`);
    console.log(`wrote ${path.pathname}`);
  }
  return failures;
}

const mode = process.argv.includes("--spike") ? "spike" : "demo";
if (process.argv.includes("--help")) {
  console.log("usage: npm run demo [-- --spike]\n  demo:   full Agent Budget Guard story (CONTRACT_ID or WASM_PATH)\n  --spike: read-back against the verified spike vault");
  process.exit(0);
}

(mode === "spike" ? spikeReadback() : fullDemo())
  .then((failed) => {
    if (failed > 0) {
      console.error(`\n${failed} assert(s) FAILED`);
      process.exit(1);
    }
    console.log("\nall asserts passed");
  })
  .catch((err) => {
    console.error(`\ndemo failed: ${err.stack ?? err.message}`);
    process.exit(1);
  });
