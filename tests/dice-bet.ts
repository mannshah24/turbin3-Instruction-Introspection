import * as anchor from "@coral-xyz/anchor";
import { Program } from "@coral-xyz/anchor";
import { DiceBet } from "../target/types/dice_bet";
import {
  Keypair,
  LAMPORTS_PER_SOL,
  PublicKey,
  SYSVAR_INSTRUCTIONS_PUBKEY,
  Transaction,
} from "@solana/web3.js";
import { assert, expect } from "chai";

const { BN } = anchor;

const PAYOUT_MULTIPLIER = 2;

describe("Probabilistic Settlement Engine", () => {
  const provider = anchor.AnchorProvider.env();
  anchor.setProvider(provider);

  const program = anchor.workspace.diceBet as Program<DiceBet>;
  const connection = provider.connection;

  // The provider wallet plays the role of the house authority.
  const houseAuthority = provider.wallet.publicKey;

  const [housePda] = PublicKey.findProgramAddressSync(
    [Buffer.from("house"), houseAuthority.toBuffer()],
    program.programId
  );

  const betPda = (player: PublicKey, seed: anchor.BN) =>
    PublicKey.findProgramAddressSync(
      [Buffer.from("bet"), player.toBuffer(), seed.toArrayLike(Buffer, "le", 8)],
      program.programId
    )[0];

  // Airdrop helper.
  const fund = async (pubkey: PublicKey, sol: number) => {
    const sig = await connection.requestAirdrop(pubkey, sol * LAMPORTS_PER_SOL);
    await connection.confirmTransaction(sig, "confirmed");
  };

  const newPlayer = async (sol = 5): Promise<Keypair> => {
    const kp = Keypair.generate();
    await fund(kp.publicKey, sol);
    return kp;
  };

  const placeBet = async (
    player: Keypair,
    seed: anchor.BN,
    amount: anchor.BN,
    guess: number
  ) => {
    const bet = betPda(player.publicKey, seed);
    await program.methods
      .placeBet(seed, amount, guess)
      .accounts({
        player: player.publicKey,
        house: housePda,
        bet,
      })
      .signers([player])
      .rpc();
    return bet;
  };

  // Build a [commit_result, resolve_bet] transaction and send it.
  const resolveWith = async (
    player: Keypair,
    bet: PublicKey,
    roll: number,
    opts: { committedBet?: PublicKey; signer?: Keypair } = {}
  ) => {
    const committedBet = opts.committedBet ?? bet;
    const commitIx = await program.methods
      .commitResult({ bet: committedBet, roll })
      .accounts({ house: housePda, authority: houseAuthority })
      .instruction();

    const resolveIx = await program.methods
      .resolveBet()
      .accounts({
        player: player.publicKey,
        house: housePda,
        bet,
        instructions: SYSVAR_INSTRUCTIONS_PUBKEY,
      })
      .instruction();

    const tx = new Transaction().add(commitIx, resolveIx);
    return provider.sendAndConfirm(tx, []);
  };

  it("House Initialization: provisions treasury PDA and seeds the prize pool", async () => {
    const funding = new BN(10 * LAMPORTS_PER_SOL);
    await program.methods
      .initializeHouse(funding)
      .accounts({ authority: houseAuthority, house: housePda })
      .rpc();

    const house = await program.account.house.fetch(housePda);
    assert.ok(house.authority.equals(houseAuthority));

    const lamports = (await connection.getAccountInfo(housePda))!.lamports;
    assert.isAtLeast(lamports, funding.toNumber());
  });

  it("Position Entry: escrows player stake and records prediction", async () => {
    const player = await newPlayer();
    const seed = new BN(1);
    const amount = new BN(1 * LAMPORTS_PER_SOL);

    const houseBefore = (await connection.getAccountInfo(housePda))!.lamports;
    const bet = await placeBet(player, seed, amount, 4);

    const betAcc = await program.account.bet.fetch(bet);
    assert.ok(betAcc.player.equals(player.publicKey));
    assert.equal(betAcc.guess, 4);
    assert.equal(betAcc.amount.toString(), amount.toString());

    const houseAfter = (await connection.getAccountInfo(housePda))!.lamports;
    assert.equal(houseAfter - houseBefore, amount.toNumber());
  });

  it("Settlement Resolution — WIN: disburses payout via oracle introspection", async () => {
    const player = await newPlayer();
    const seed = new BN(2);
    const amount = new BN(1 * LAMPORTS_PER_SOL);
    const guess = 5;
    const bet = await placeBet(player, seed, amount, guess);

    const betRent = (await connection.getAccountInfo(bet))!.lamports;
    const before = await connection.getBalance(player.publicKey);

    // House commits the winning roll, then resolve introspects it.
    await resolveWith(player, bet, guess);

    const after = await connection.getBalance(player.publicKey);
    const payout = amount.toNumber() * PAYOUT_MULTIPLIER;
    // Player receives the payout plus the reclaimed bet rent (bet is closed).
    assert.equal(after - before, payout + betRent);

    const closed = await connection.getAccountInfo(bet);
    assert.isNull(closed);
  });

  it("Settlement Resolution — LOSS: retains stake in protocol treasury", async () => {
    const player = await newPlayer();
    const seed = new BN(3);
    const amount = new BN(1 * LAMPORTS_PER_SOL);
    const guess = 6;
    const bet = await placeBet(player, seed, amount, guess);

    const betRent = (await connection.getAccountInfo(bet))!.lamports;
    const before = await connection.getBalance(player.publicKey);

    // House commits a losing roll.
    await resolveWith(player, bet, 1);

    const after = await connection.getBalance(player.publicKey);
    // Only the bet rent comes back; no payout.
    assert.equal(after - before, betRent);

    const closed = await connection.getAccountInfo(bet);
    assert.isNull(closed);
  });

  it("Introspection Guard: rejects settlement without preceding oracle commitment", async () => {
    const player = await newPlayer();
    const seed = new BN(4);
    const amount = new BN(1 * LAMPORTS_PER_SOL);
    const bet = await placeBet(player, seed, amount, 3);

    const resolveIx = await program.methods
      .resolveBet()
      .accounts({
        player: player.publicKey,
        house: housePda,
        bet,
        instructions: SYSVAR_INSTRUCTIONS_PUBKEY,
      })
      .instruction();

    try {
      await provider.sendAndConfirm(new Transaction().add(resolveIx), []);
      assert.fail("resolve_bet should have failed without commit_result");
    } catch (err) {
      expect(String(err)).to.match(
        /MissingResultInstruction|custom program error/i
      );
    }
  });

  it("Introspection Guard: rejects settlement when oracle references divergent position", async () => {
    const player = await newPlayer();
    const seed = new BN(5);
    const amount = new BN(1 * LAMPORTS_PER_SOL);
    const bet = await placeBet(player, seed, amount, 2);

    const otherBet = betPda(player.publicKey, new BN(999));

    try {
      await resolveWith(player, bet, 2, { committedBet: otherBet });
      assert.fail("resolve_bet should reject a result for another bet");
    } catch (err) {
      expect(String(err)).to.match(/BetMismatch|custom program error/i);
    }
  });

  it("Authority Validation: rejects oracle commitment from unauthorized signer", async () => {
    const impostor = Keypair.generate();
    const bet = betPda(impostor.publicKey, new BN(1));

    try {
      await program.methods
        .commitResult({ bet, roll: 3 })
        .accounts({ house: housePda, authority: impostor.publicKey })
        .signers([impostor])
        .rpc();
      assert.fail("commit_result should reject a non-house authority");
    } catch (err) {
      expect(String(err)).to.match(
        /HouseAuthorityMismatch|custom program error/i
      );
    }
  });
});
