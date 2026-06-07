import * as anchor from "@coral-xyz/anchor";
import { Program } from "@coral-xyz/anchor";
import { BurnAmm } from "../target/types/burn_amm";
import {
  Keypair,
  LAMPORTS_PER_SOL,
  PublicKey,
  SystemProgram,
  SYSVAR_INSTRUCTIONS_PUBKEY,
  Transaction,
} from "@solana/web3.js";
import {
  ASSOCIATED_TOKEN_PROGRAM_ID,
  TOKEN_PROGRAM_ID,
  createMint,
  createBurnInstruction,
  getAccount,
  getAssociatedTokenAddressSync,
  getMint,
  getOrCreateAssociatedTokenAccount,
  mintTo,
} from "@solana/spl-token";
import { assert, expect } from "chai";

const { BN } = anchor;

const DECIMALS = 6;
const ONE = 10 ** DECIMALS;

describe("Burn-Gated AMM Redemption Vault", () => {
  const provider = anchor.AnchorProvider.env();
  anchor.setProvider(provider);

  const program = anchor.workspace.burnAmm as Program<BurnAmm>;
  const connection = provider.connection;
  const payer = (provider.wallet as anchor.Wallet).payer;

  let assetMint: PublicKey;
  let pool: PublicKey;
  let redeemableMint: PublicKey;
  let vault: PublicKey;

  // A user that deposits and later redeems.
  const user = Keypair.generate();
  let userAsset: PublicKey;
  let userRedeemable: PublicKey;

  const fund = async (pubkey: PublicKey, sol: number) => {
    const sig = await connection.requestAirdrop(pubkey, sol * LAMPORTS_PER_SOL);
    await connection.confirmTransaction(sig, "confirmed");
  };

  before(async () => {
    await fund(user.publicKey, 5);

    // The underlying asset mint (authority = payer wallet).
    assetMint = await createMint(
      connection,
      payer,
      payer.publicKey,
      null,
      DECIMALS
    );

    [pool] = PublicKey.findProgramAddressSync(
      [Buffer.from("pool"), assetMint.toBuffer()],
      program.programId
    );
    [redeemableMint] = PublicKey.findProgramAddressSync(
      [Buffer.from("redeemable"), pool.toBuffer()],
      program.programId
    );
    vault = getAssociatedTokenAddressSync(assetMint, pool, true);

    // User's asset account, pre-funded with 1000 tokens.
    const userAssetAcc = await getOrCreateAssociatedTokenAccount(
      connection,
      payer,
      assetMint,
      user.publicKey
    );
    userAsset = userAssetAcc.address;
    await mintTo(connection, payer, assetMint, userAsset, payer, 1000 * ONE);
  });

  it("Pool Initialization: provisions pool PDA, redeemable mint, and asset vault", async () => {
    await program.methods
      .initializePool()
      .accountsPartial({
        authority: payer.publicKey,
        assetMint,
        pool,
        redeemableMint,
        vault,
        tokenProgram: TOKEN_PROGRAM_ID,
        associatedTokenProgram: ASSOCIATED_TOKEN_PROGRAM_ID,
        systemProgram: SystemProgram.programId,
      })
      .rpc();

    const poolAcc = await program.account.pool.fetch(pool);
    assert.ok(poolAcc.assetMint.equals(assetMint));
    assert.ok(poolAcc.redeemableMint.equals(redeemableMint));
    assert.ok(poolAcc.vault.equals(vault));

    const mintInfo = await getMint(connection, redeemableMint);
    assert.ok(mintInfo.mintAuthority?.equals(pool));
    assert.equal(mintInfo.decimals, DECIMALS);

    // The user's redeemable token account (created now for later tests).
    const ata = await getOrCreateAssociatedTokenAccount(
      connection,
      payer,
      redeemableMint,
      user.publicKey
    );
    userRedeemable = ata.address;
  });

  it("Deposit Execution: escrows underlying asset and mints redeemable tokens at 1:1 parity", async () => {
    const amount = new BN(200 * ONE);

    await program.methods
      .deposit(amount)
      .accountsPartial({
        user: user.publicKey,
        pool,
        redeemableMint,
        vault,
        userAsset,
        userRedeemable,
        tokenProgram: TOKEN_PROGRAM_ID,
      })
      .signers([user])
      .rpc();

    const vaultBal = (await getAccount(connection, vault)).amount;
    const redeemableBal = (await getAccount(connection, userRedeemable)).amount;
    assert.equal(vaultBal.toString(), (200 * ONE).toString());
    assert.equal(redeemableBal.toString(), (200 * ONE).toString());
  });

  // Build a [burn, payout] transaction.
  const burnThenPayout = async (
    burnAmount: number,
    payoutAmount: anchor.BN,
    burnAuthority: Keypair = user
  ) => {
    const burnIx = createBurnInstruction(
      userRedeemable,
      redeemableMint,
      burnAuthority.publicKey,
      burnAmount
    );
    const payoutIx = await program.methods
      .payout(payoutAmount)
      .accountsPartial({
        user: user.publicKey,
        pool,
        vault,
        userAsset,
        tokenProgram: TOKEN_PROGRAM_ID,
        instructions: SYSVAR_INSTRUCTIONS_PUBKEY,
      })
      .instruction();

    const tx = new Transaction().add(burnIx, payoutIx);
    const signers = burnAuthority === user ? [user] : [user, burnAuthority];
    return provider.sendAndConfirm(tx, signers);
  };

  it("Settlement Lifecycle: releases underlying asset exclusively after verified burn introspection", async () => {
    const redeem = 50 * ONE;

    const assetBefore = (await getAccount(connection, userAsset)).amount;
    const vaultBefore = (await getAccount(connection, vault)).amount;
    const supplyBefore = (await getMint(connection, redeemableMint)).supply;

    await burnThenPayout(redeem, new BN(redeem));

    const assetAfter = (await getAccount(connection, userAsset)).amount;
    const vaultAfter = (await getAccount(connection, vault)).amount;
    const supplyAfter = (await getMint(connection, redeemableMint)).supply;

    assert.equal((assetAfter - assetBefore).toString(), redeem.toString());
    assert.equal((vaultBefore - vaultAfter).toString(), redeem.toString());
    assert.equal((supplyBefore - supplyAfter).toString(), redeem.toString());
  });

  it("Introspection Guard: rejects settlement when no preceding burn exists in pipeline", async () => {
    const payoutIx = await program.methods
      .payout(new BN(10 * ONE))
      .accountsPartial({
        user: user.publicKey,
        pool,
        vault,
        userAsset,
        tokenProgram: TOKEN_PROGRAM_ID,
        instructions: SYSVAR_INSTRUCTIONS_PUBKEY,
      })
      .instruction();

    try {
      await provider.sendAndConfirm(new Transaction().add(payoutIx), [user]);
      assert.fail("payout should fail without a preceding burn");
    } catch (err) {
      expect(String(err)).to.match(
        /MissingBurnInstruction|custom program error/i
      );
    }
  });

  it("Introspection Guard: rejects settlement when preceding instruction is not a burn", async () => {
    // Precede payout with a plain SOL transfer instead of a burn.
    const decoyIx = SystemProgram.transfer({
      fromPubkey: user.publicKey,
      toPubkey: payer.publicKey,
      lamports: 1,
    });
    const payoutIx = await program.methods
      .payout(new BN(10 * ONE))
      .accountsPartial({
        user: user.publicKey,
        pool,
        vault,
        userAsset,
        tokenProgram: TOKEN_PROGRAM_ID,
        instructions: SYSVAR_INSTRUCTIONS_PUBKEY,
      })
      .instruction();

    try {
      await provider.sendAndConfirm(
        new Transaction().add(decoyIx, payoutIx),
        [user]
      );
      assert.fail("payout should reject a non-burn preceding instruction");
    } catch (err) {
      expect(String(err)).to.match(
        /NotABurnInstruction|custom program error/i
      );
    }
  });

  it("Introspection Guard: rejects settlement when burn quantity diverges from payout amount", async () => {
    try {
      // Burn 10, try to pay out 25.
      await burnThenPayout(10 * ONE, new BN(25 * ONE));
      assert.fail("payout should reject a burn/payout amount mismatch");
    } catch (err) {
      expect(String(err)).to.match(
        /BurnAmountMismatch|custom program error/i
      );
    }
  });
});
